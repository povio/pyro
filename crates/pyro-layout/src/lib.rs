//! pyro-dom's layout queries (`getBoundingClientRect`, `offset*`, `client*`,
//! `scroll*`, hit testing, text ranges) answered by Blitz: the same layout
//! `captureScreenshot` and `printToPDF` paint.
//!
//! Layout queries are synchronous on the browser thread, and the render
//! thread's documents are its own, so the browser thread keeps a second
//! `Renderer` here, with one persistent Blitz document per page document.
//! When a layout query finds the DOM, styles or viewport changed since the
//! last one, the source sends pyro-dom's change journal (else the keyed node
//! list), the mirror applies what changed and Blitz relays out
//! incrementally (`pyro_dom::layout::GeometrySource`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use pyro_dom::geometry::{BoxPosition, ExternalSticky, ExternalWord};
use pyro_dom::layout::{ExternalBox, ExternalGeometry, GeometrySource, Layout, SubresourceLoader};
use pyro_dom::snapshot::RenderHtml;
use pyro_dom::style::StyleEngine;
use pyro_dom::{Dom, NodeId};
use pyro_render::{Fetcher, Live, Renderer, Snapshot, Tree};

thread_local! {
    static RENDERER: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

/// In a `serve --fork` template: the template must not start threads
/// before it forks, which system font enumeration through CoreText does.
/// With fork-safe fonts (`pyro_render::use_fork_safe_fonts`, which the
/// template loads first) Blitz geometry runs in the template too, and forked
/// children inherit its warm documents; otherwise the template boots
/// prepared pages without geometry and each child lays them out after the
/// fork.
static IN_TEMPLATE: AtomicBool = AtomicBool::new(false);

/// Marks this process as a fork template (`true`) or one of its children
/// leaving it (`false`).
pub fn set_fork_template(template: bool) {
    IN_TEMPLATE.store(template, Ordering::Relaxed);
    pyro_render::set_parallel_layout(!template);
}

static CALLS: AtomicU64 = AtomicU64::new(0);
/// Every layout sync of the process (not reset; CDP Performance.getMetrics).
static TOTAL_CALLS: AtomicU64 = AtomicU64::new(0);
/// Syncs from pyro-dom's change journal (the rest sent the whole tree).
static DELTAS: AtomicU64 = AtomicU64::new(0);
/// Timers, running only while `pyro_render::profiling` is on.
static SNAPSHOT_NS: AtomicU64 = AtomicU64::new(0);
static LAYOUT_NS: AtomicU64 = AtomicU64::new(0);
static READ_NS: AtomicU64 = AtomicU64::new(0);

/// `PYRO_GEOMETRY_PROFILE=1`: time in syncs, whole-document reads and box
/// reads, printed to stderr every 250 syncs (diagnostic; turns
/// `pyro_render::profiling` on for the counters it prints).
mod profile {
    use std::cell::Cell;
    use std::time::Duration;
    thread_local! {
        static T: Cell<[(u64, Duration); 4]> = const { Cell::new([(0, Duration::ZERO); 4]) };
    }
    pub(crate) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("PYRO_GEOMETRY_PROFILE").is_some())
    }
    /// 0 sync, 1 full rebuild, 2 whole document, 3 element box.
    pub(crate) fn add(i: usize, d: Duration) {
        T.with(|t| {
            let mut v = t.get();
            v[i].0 += 1;
            v[i].1 += d;
            t.set(v);
            if i == 0 && v[0].0 % 250 == 0 {
                let ms = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e6;
                eprintln!(
                    "pyro-geometry-profile pid={} sync={}/{:?} rebuild={}/{:?} document={}/{:?} box={}/{:?} delta-build={:.0}ms blitz={:.0}ms mirror/settle/resolve={:?} phases(style,damage,construct,pconstruct,layout,transform,paint_tree,c_damage,subdocs)={:.0?} inline-rebuilds/bytes={:?} calls/deltas={}/{} restyled={} styled/matched/shared/reused={:?}",
                    std::process::id(), v[0].0, v[0].1, v[1].0, v[1].1, v[2].0, v[2].1, v[3].0, v[3].1,
                    ms(&super::SNAPSHOT_NS), ms(&super::LAYOUT_NS), pyro_render::sync_profile::peek(), pyro_render::blitz_phases(), pyro_render::blitz_rebuilds(), super::CALLS.load(std::sync::atomic::Ordering::Relaxed), super::DELTAS.load(std::sync::atomic::Ordering::Relaxed), pyro_render::blitz_restyles(), pyro_render::blitz_style_stats()
                );
            }
        });
    }
}

/// `PYRO_GEOMETRY_DEBUG=1`: describe elements whose box is empty (diagnostic).
fn geometry_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PYRO_GEOMETRY_DEBUG").is_some())
}

/// Bumped when a sub-resource arrives that documents may have been laid out
/// without (a font or image fetched in the background): each page's
/// document is built again at its next layout query. Bodies loaded through a
/// document's network count in its identity's
/// [`pyro_dom::layout::SubresourceBodies::arrived`] instead, which rebuilds
/// only the documents of that identity.
static RESOURCES: AtomicU64 = AtomicU64::new(0);

/// A sub-resource arrived: documents laid out before it lay out again.
pub fn resources_changed() {
    RESOURCES.fetch_add(1, Ordering::Relaxed);
}

/// Base URL of a document whose URL was not given.
const BLANK: &str = "about:blank";

/// Layouts since the last call: count, journal syncs, and milliseconds
/// building the node list, applying it and laying out, and reading boxes
/// (the milliseconds only while `pyro_render::profiling` is on).
pub fn take_stats() -> (u64, u64, f64, f64, f64) {
    let ms = |a: &AtomicU64| a.swap(0, Ordering::Relaxed) as f64 / 1e6;
    (
        CALLS.swap(0, Ordering::Relaxed),
        DELTAS.swap(0, Ordering::Relaxed),
        ms(&SNAPSHOT_NS),
        ms(&LAYOUT_NS),
        ms(&READ_NS),
    )
}

/// Layout syncs (each a restyle and relayout of what changed) since the
/// process started; unlike [`take_stats`], nothing resets it.
pub fn peek_layout_count() -> u64 {
    TOTAL_CALLS.load(Ordering::Relaxed)
}

/// Makes the fetcher of a document's sub-resources from the document's
/// network (`None` until the embedder gives it one).
pub type FetcherFactory = Rc<dyn Fn(Option<&Arc<dyn SubresourceLoader>>) -> Arc<dyn Fetcher>>;

/// Makes this thread's new documents take their geometry from Blitz,
/// loading sub-resources through `fetcher`.
pub fn install(fetcher: Arc<dyn Fetcher>) {
    install_with(Rc::new(move |_| fetcher.clone()));
}

/// [`install`] with a fetcher per document: `fetchers` makes each document's
/// from its network ([`GeometrySource::set_subresource_loader`]), so what it
/// is laid out with loads the way its own sub-resource requests go.
pub fn install_with(fetchers: FetcherFactory) {
    pyro_dom::picture::set_media_font_provider(Some(pyro_render::media_font_metrics));
    // pyro: before a page's scripts draw on a canvas (an SVG image, a `filter`).
    pyro_render::register_hooks();
    if profile::on() {
        pyro_render::profiling::enable();
    }
    pyro_dom::layout::set_geometry_source_factory(Some(Rc::new(move || {
        Rc::new(BlitzGeometry {
            page: NEXT_PAGE.fetch_add(1, Ordering::Relaxed),
            synced: Default::default(),
            undisplayed: Default::default(),
            undisplayed_populated: Default::default(),
            had_frames: Default::default(),
            last_canvas_placeholders: Default::default(),
            sheets: Default::default(),
            resources: std::cell::Cell::new(RESOURCES.load(Ordering::Relaxed)),
            scroll_stale: Default::default(),
            scroll_layout_stale: Default::default(),
            base_url: RefCell::new(BaseUrl::new(BLANK)),
            doc_base_cache: Default::default(),
            snapshot_base: RefCell::new(Default::default()),
            snapshot_quirks: Default::default(),
            snapshot_adopted_version: Default::default(),
            fetcher: RefCell::new(fetchers(None)),
            loader: RefCell::new(None),
            fetchers: fetchers.clone(),
            referenced_images: Default::default(),
            last_image_owners_stamp: Default::default(),
            last_interaction: Default::default(),
            uses_scroll_markers: Default::default(),
            last_doc_adopted: Default::default(),
            last_style_only: Default::default(),
            had_incremental_sync: Default::default(),
            last_track_style_changes: Default::default(),
            last_popover_anchors: Default::default(),
            mirror_dirty: Default::default(),
            has_inline_attr_fn: Default::default(),
            deferred_inert_version: Default::default(),
            inert_attr_cache: Default::default(),
        }) as Rc<dyn GeometrySource>
    })));
}

/// Undoes [`install`] and drops this thread's renderer with the documents,
/// fonts and images it holds: a browser thread between two clients keeps no
/// page's rendering state (the next `install` and the next layout make them
/// again). The fetcher, which reaches the old client's network, goes too.
pub fn release_thread() {
    pyro_dom::picture::set_media_font_provider(None);
    pyro_dom::layout::set_geometry_source_factory(None);
    let renderer = RENDERER.with(|r| r.try_borrow_mut().ok().and_then(|mut r| r.take()));
    drop(renderer);
}

/// The Blitz document of one page document.
/// DOM version, style generation, viewport (width, height, device pixel
/// ratio bits, dark) and style invalidations.
type SyncedAt = (u64, u64, pyro_render::ViewportKey, u64);

/// A document's base URL as given, and parsed once when it is set: links
/// resolve against the parsed form on every sync, while the snapshot keeps
/// the original text (`Url` normalizes it).
/// pyro: a DOM's frame table ([`pyro_dom::Dom::frame_table`]) as the renderer takes it.
pub fn frame_table(table: pyro_dom::FrameTable) -> pyro_render::FrameTable {
    let entries = table
        .entries
        .into_iter()
        .map(|(index, frame)| {
            let version = frame.version();
            let content = pyro_render::FrameContent {
                html: frame.html,
                url: frame.url,
                document_url: frame.document_url,
                scroll: frame.scroll,
                client: frame.client,
                frames: frame_table(frame.frames),
                version,
                sheets: frame.sheets,
                highlights: frame.highlights,
                vertical_scroll_disabled: frame.vertical_scroll_disabled,
                xml_document: frame.xml_document,
            };
            (index, content)
        })
        .collect();
    std::sync::Arc::new(pyro_render::FrameTableData { nonce: table.nonce, entries })
}

/// pyro: what layout's loader keys a request's options as (the client aside: the key's document).
fn request_options(options: &pyro_render::FetchOptions) -> pyro_dom::layout::SubresourceOptions {
    pyro_dom::layout::SubresourceOptions {
        crossorigin: options.cors.map(|credentials| match credentials {
            pyro_render::CorsCredentials::SameOrigin => "anonymous".to_owned(),
            pyro_render::CorsCredentials::Include => "use-credentials".to_owned(),
        }),
        integrity: options.integrity.clone(),
        referrer: options.referrer.as_ref().map(|url| url.as_str().to_owned()),
        referrer_policy: options.referrer_policy.clone(),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct InteractionState {
    hovered: Option<u64>,
    focused: Option<u64>,
    active: Option<u64>,
    focus_visible: bool,
    vertical_scroll_disabled: bool,
    navigation_urls: (Option<String>, Option<String>, Option<String>),
    marker_group: Option<(u64, bool)>,
    selection: Option<(u64, u64)>,
    style_only: bool,
}

#[derive(Clone)]
struct BaseUrl {
    text: String,
    parsed: Option<url::Url>,
}

impl BaseUrl {
    fn new(text: &str) -> Self {
        Self { text: text.to_owned(), parsed: url::Url::parse(text).ok() }
    }
}

pub struct BlitzGeometry {
    page: u64,
    base_url: RefCell<BaseUrl>,
    /// Cached `<base href>` parsed URL so repeated syncs don't re-parse the same URL.
    doc_base_cache: RefCell<Option<(String, BaseUrl)>>,
    /// pyro: the base URL the last whole snapshot resolved against ([`Self::document_base`]); a
    /// delta resolves against it too, so a changed base takes a whole snapshot.
    snapshot_base: RefCell<(String, String)>,
    /// pyro: the quirks and limited-quirks modes of the last whole snapshot's document; a delta
    /// carries neither, so a changed mode (`document.open()` then a written doctype) takes a whole
    /// snapshot, which rebuilds the renderer's document in that mode.
    snapshot_quirks: std::cell::Cell<(bool, bool)>,
    /// `StyleEngine::adopted_version` at the last whole snapshot.
    snapshot_adopted_version: std::cell::Cell<u64>,
    /// Loads the document's sub-resources: made by `fetchers` from `loader`.
    fetcher: RefCell<Arc<dyn Fetcher>>,
    /// The document's network (`None` until the embedder gives it one).
    loader: RefCell<Option<Arc<dyn SubresourceLoader>>>,
    fetchers: FetcherFactory,
    /// The DOM version, style generation, viewport and style invalidations
    /// it was last synced at.
    synced: std::cell::Cell<Option<SyncedAt>>,
    /// [`BlitzGeometry::arrivals`] when its document was built.
    resources: std::cell::Cell<u64>,
    /// pyro: scroll offsets were told ([`GeometrySource::set_scroll`]) to a document that uses
    /// scroll markers, which follow them: it syncs again (`stale`).
    scroll_stale: std::cell::Cell<bool>,
    /// pyro: told scroll offsets that no layout has seen yet. A style-only sync (a computed-style
    /// read) clears `scroll_stale` but resolves no layout, so the damage the offsets made (a
    /// `position-try` fallback that follows a scroller) waits for the next geometry read, which
    /// must still sync ([`GeometrySource::layout_stale`]); a full sync clears it.
    scroll_layout_stale: std::cell::Cell<bool>,
    /// Each style sheet's owner, whether it is a `<style>`, and its text's
    /// revision (`StyleEngine::sheet_revision`), as last synced (see
    /// [`BlitzGeometry::changed_style_sheets`]).
    sheets: RefCell<Vec<(NodeId, bool, u64)>>,
    /// Styles resolved on demand for elements in `display: none` subtrees
    /// (`getComputedStyle` on a closed menu's items), by key, until the next
    /// sync: Stylo keeps none on such nodes, and resolving one matches every
    /// rule again (a `:has()` rule walks the subtree each time), which page
    /// scripts reading them in a loop turned into seconds per task. Chromium
    /// keeps them until the next style recalc too.
    undisplayed: RefCell<rustc_hash::FxHashMap<u64, style::servo_arc::Arc<style::properties::ComputedValues>>>,
    /// Whether `undisplayed` may have entries in the renderer's mirror.
    undisplayed_populated: std::cell::Cell<bool>,
    /// Whether the last synced document had non-empty frame table entries.
    had_frames: std::cell::Cell<bool>,
    /// Last canvas placeholder sizes sent to the renderer.
    last_canvas_placeholders: RefCell<Vec<(u64, (u32, u32))>>,
    /// pyro: the image requests its document referenced at the last sync, by body key (each as
    /// requested and as stored, `SubresourceBodies::effective_key`): what a later sync no longer
    /// references is released ([`BlitzGeometry::retain_referenced_images`]).
    referenced_images: RefCell<rustc_hash::FxHashSet<pyro_dom::layout::LayoutBodyKey>>,
    last_image_owners_stamp: std::cell::Cell<Option<(u64, u64)>>,
    last_interaction: RefCell<Option<InteractionState>>,
    uses_scroll_markers: std::cell::Cell<bool>,
    /// Deduplicated non-empty document `adoptedStyleSheets` texts as last synced
    /// (only `Some` when the document had no shadow roots, so adopted keys are `1..=len`).
    last_doc_adopted: RefCell<Option<Vec<Rc<str>>>>,
    /// Whether the last sync was `style_only`.
    last_style_only: std::cell::Cell<bool>,
    /// Whether any incremental update mutated the current Mirror after its fresh build.
    had_incremental_sync: std::cell::Cell<bool>,
    /// Last `track_style_changes` value applied to the current Mirror.
    last_track_style_changes: std::cell::Cell<Option<bool>>,
    /// Last `popover_anchor_keys` sent to the current Mirror.
    last_popover_anchors: RefCell<Vec<(u64, u64)>>,
    /// Set when a direct Mirror mutator (e.g. `force_content_visibility`, `set_transition_*`,
    /// `set_canvases`) modified Mirror state since the last sync.
    mirror_dirty: std::cell::Cell<bool>,
    /// Whether any element's inline `style` attribute contained `attr(` (disables inert `data-*`/`aria-*` skip).
    has_inline_attr_fn: std::cell::Cell<bool>,
    /// Earliest DOM version whose inert `data-*`/`aria-*` attribute mutations were skipped, so a
    /// subsequent non-inert sync or stylesheet change seamlessly catches up from this version.
    deferred_inert_version: std::cell::Cell<Option<u64>>,
    /// Cached per-`(sheet_generation, adopted_version)` set of `attr_name_hash`es for `data-*` /
    /// `aria-*` tokens appearing in author stylesheets (`None` = unsafe/unscanned, e.g. `@import` or CSS escapes).
    inert_attr_cache: RefCell<Option<(u64, u64, Option<rustc_hash::FxHashSet<u64>>)>>,
}

impl Drop for BlitzGeometry {
    fn drop(&mut self) {
        let _ = RENDERER.try_with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                if let Some(r) = r.as_mut() {
                    r.forget(self.page);
                }
            }
        });
    }
}

/// pyro-dom's render tree as pyro-render takes it.
fn animation_effect(e: &pyro_dom::animation::Effect) -> pyro_render::animation::Effect {
    use pyro_dom::animation as a;
    use pyro_render::animation as b;
    let composite = |c: a::Composite| match c {
        a::Composite::Replace => b::Composite::Replace,
        a::Composite::Add => b::Composite::Add,
        a::Composite::Accumulate => b::Composite::Accumulate,
    };
    b::Effect {
        keyframes: match &e.keyframes {
            a::Keyframes::Css { name, easing, composite: c } => {
                b::Keyframes::Css { name: style::Atom::from(&**name), easing: easing.clone(), composite: composite(*c) }
            }
            a::Keyframes::Text(text) => b::Keyframes::Text(Arc::new(b::TextKeyframes {
                frames: text
                    .frames
                    .iter()
                    .map(|f| b::TextKeyframe {
                        offset: f.offset,
                        easing: f.easing.clone(),
                        composite: f.composite.map(composite),
                        declarations: f.declarations.clone(),
                        attr_tainted: f.attr_tainted,
                    })
                    .collect(),
            })),
        },
        progress: e.progress,
        before: e.before,
        easing: e.easing.clone(),
        composite: composite(e.composite),
        iteration_accumulate: e.iteration_accumulate,
        range_offsets: None,
        timeline: e.timeline.map(|t| b::TimelineDriven {
            index: t.index,
            iterations: t.iterations,
            direction: t.direction,
            fill: t.fill,
            delay_ms: t.delay_ms,
            duration_ms: t.duration_ms,
            pseudo: t.pseudo,
        }),
    }
}

/// pyro-dom's animated values as pyro-render takes them.
pub fn animation_frame(frame: &pyro_dom::animation::AnimationFrame) -> pyro_render::AnimationFrame {
    use pyro_render::animation as b;
    let effect = animation_effect;
    frame
        .elements
        .iter()
        .map(|el| {
            (
                el.key,
                b::ElementEffects {
                    transitions: el.transitions.iter().map(effect).collect(),
                    animations: el.animations.iter().map(effect).collect(),
                    current: el.current.iter().map(effect).collect(),
                    marker: el.marker.iter().map(effect).collect(),
                    backdrop: el.backdrop.iter().map(effect).collect(),
                    first_letter: el.first_letter.iter().map(effect).collect(),
                    first_line: el.first_line.iter().map(effect).collect(),
                    checkmark: el.checkmark.iter().map(effect).collect(),
                    picker_icon: el.picker_icon.iter().map(effect).collect(),
                    pseudos: std::array::from_fn(|i| b::PseudoEffects {
                        transitions: el.pseudos[i].transitions.iter().map(effect).collect(),
                        animations: el.pseudos[i].animations.iter().map(effect).collect(),
                    }),
                    picker: b::PseudoEffects {
                        transitions: el.picker.transitions.iter().map(effect).collect(),
                        animations: el.picker.animations.iter().map(effect).collect(),
                    },
                },
            )
        })
        .collect()
}

#[inline]
fn external(b: pyro_render::LayoutBox) -> ExternalBox {
    ExternalBox {
        x: b.x,
        y: b.y,
        width: b.width,
        height: b.height,
        client_width: b.client_width,
        client_height: b.client_height,
        scroll_width: b.scroll_width,
        scroll_height: b.scroll_height,
        scroll_reversed: b.scroll_reversed,
        fixed: b.fixed,
        border: b.border,
        padding: b.padding,
        position: match b.position {
            pyro_render::BoxPosition::Static => BoxPosition::Static,
            pyro_render::BoxPosition::Relative => BoxPosition::Relative,
            pyro_render::BoxPosition::Absolute => BoxPosition::Absolute,
            pyro_render::BoxPosition::Fixed => BoxPosition::Fixed,
            pyro_render::BoxPosition::Sticky => BoxPosition::Sticky,
        },
        hidden: b.hidden,
        layout_origin: b.layout_origin,
        items_in_phases: b.items_in_phases,
    }
}

impl BlitzGeometry {
    /// The page's Blitz document (`Renderer` page id on this thread).
    pub fn page(&self) -> u64 {
        self.page
    }

    /// Sub-resources that arrived for this document: through any fetcher
    /// ([`resources_changed`]) and through its network's identity. Both only
    /// grow, so a change in the sum is an arrival.
    fn arrivals(&self) -> u64 {
        let own = self.loader.borrow().as_ref().map_or(0, |l| l.bodies().arrivals());
        RESOURCES.load(Ordering::Relaxed).wrapping_add(own)
    }

    /// The `<style>` text and link-to-URL resolvers the render tree uses;
    /// with `sheets`, linked sheet texts are collected by absolute URL (a
    /// whole-tree snapshot carries them, a delta does not).
    fn render_opts<'a>(
        dom: &'a Dom,
        style: &'a StyleEngine,
        base: Option<&'a url::Url>,
        sheets: Option<&'a RefCell<HashMap<String, String>>>,
    ) -> (impl Fn(NodeId) -> Option<String> + 'a, impl Fn(NodeId) -> Option<String> + 'a) {
        let style_text = move |owner: NodeId| style.sheet_text(dom, owner).map(str::to_owned);
        let stylesheet_href = move |link: NodeId| {
            let text = style.sheet_text(dom, link)?;
            // pyro: the sheet's own URL, its response's after redirects (its URLs resolve
            // against it), else its href.
            let url = style.sheet_base_url(dom, link, base?.as_str())?;
            if let Some(sheets) = sheets {
                sheets.borrow_mut().insert(dom.sheet_key(link), text.to_owned());
            }
            Some(url)
        };
        (style_text, stylesheet_href)
    }

    /// pyro: the base URL the document's URLs resolve against, as a screenshot's renderer takes
    /// it (`PageDom::render_base_url`): a `<base href>`'s, else the frame's (`set_base_url`; a
    /// srcdoc document's is its parent's). The URLs layout loads (a style attribute's, a rule's a
    /// script inserted) are then the ones a screenshot paints.
    fn document_base(&self, dom: &Dom, doc: NodeId) -> BaseUrl {
        match (dom.document_base_url(doc), dom.document_fallback_base_url(doc)) {
            (Ok(base), Ok(fallback)) if base != fallback => {
                if let Some((cached_text, cached)) = self.doc_base_cache.borrow().as_ref() {
                    if cached_text == base {
                        return cached.clone();
                    }
                }
                let parsed = BaseUrl::new(base);
                *self.doc_base_cache.borrow_mut() = Some((base.to_owned(), parsed.clone()));
                parsed
            }
            _ => self.base_url.borrow().clone(),
        }
    }

    /// Compares the current document base URL and location against `snapshot_base`
    /// without cloning `BaseUrl` (`String` + `url::Url`).
    fn same_snapshot_base(&self, dom: &Dom, doc: NodeId, location: &str) -> bool {
        let prev = self.snapshot_base.borrow();
        if prev.1 != location {
            return false;
        }
        match (dom.document_base_url(doc), dom.document_fallback_base_url(doc)) {
            (Ok(base), Ok(fallback)) if base != fallback => prev.0 == base,
            _ => prev.0 == self.base_url.borrow().text,
        }
    }

    /// Resets per-Mirror cached tracking state after `forget_document`.
    fn reset_mirror_tracking(&self) {
        self.synced.set(None);
        self.had_incremental_sync.set(false);
        self.last_track_style_changes.set(None);
        self.last_doc_adopted.borrow_mut().take();
        self.last_popover_anchors.borrow_mut().clear();
        self.last_interaction.borrow_mut().take();
        self.deferred_inert_version.set(None);
        self.has_inline_attr_fn.set(false);
    }

    /// Scans all author stylesheets (once per `(sheet_generation, adopted_version)`) for `data-*`
    /// and `aria-*` tokens so inert mutations to unreferenced `data-*`/`aria-*` attributes can
    /// short-circuit without touching Blitz. Returns `false` if unsafe (e.g. `@import`, CSS
    /// escapes, shadow roots, XML, or inline `attr()`).
    fn only_inert_data_aria_changes(&self, dom: &Dom, style: &StyleEngine, since: u64, sheet_gen: u64) -> bool {
        if self.has_inline_attr_fn.get()
            || dom.shadow_root_count() != 0
            || dom.is_xml_document(style.document())
        {
            return false;
        }
        let Some(changes) = dom.changes_since(since) else {
            return false;
        };
        let mut attr_hashes: [u64; 16] = [0; 16];
        let mut attr_len = 0usize;
        let mut extra_hashes: Vec<u64> = Vec::new();
        for c in changes {
            match c {
                pyro_dom::dom::Change::Pseudo => {}
                pyro_dom::dom::Change::Attr(_, hash, true) if hash != 0 => {
                    if attr_len < attr_hashes.len() {
                        if !attr_hashes[..attr_len].contains(&hash) {
                            attr_hashes[attr_len] = hash;
                            attr_len += 1;
                        }
                    } else if !attr_hashes.contains(&hash) && !extra_hashes.contains(&hash) {
                        extra_hashes.push(hash);
                    }
                }
                _ => return false,
            }
        }
        if attr_len == 0 {
            return true;
        }
        let adopted_ver = style.adopted_version();
        let mut cache = self.inert_attr_cache.borrow_mut();
        let needs_scan = !matches!(cache.as_ref(), Some((g, a, _)) if *g == sheet_gen && *a == adopted_ver);
        if needs_scan {
            let scanned = Self::scan_stylesheet_data_aria_attrs(dom, style);
            *cache = Some((sheet_gen, adopted_ver, scanned));
        }
        let Some((_, _, Some(ref referenced))) = *cache else {
            return false;
        };
        attr_hashes[..attr_len].iter().chain(extra_hashes.iter()).all(|h| !referenced.contains(h))
    }

    fn scan_stylesheet_data_aria_attrs(dom: &Dom, style: &StyleEngine) -> Option<rustc_hash::FxHashSet<u64>> {
        let mut out = rustc_hash::FxHashSet::default();
        let mut lower = String::new();
        let mut scan_css = |css: &str| -> bool {
            let bytes = css.as_bytes();
            let len = bytes.len();
            let mut i = 0;
            while i < len {
                let b = bytes[i];
                if b == b'\\' {
                    // CSS escape could spell `data-*`, `aria-*`, or `@import`: bail out safely.
                    return false;
                }
                if b == b'@' && i + 7 <= len && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"import") {
                    return false;
                }
                if (b == b'd' || b == b'D' || b == b'a' || b == b'A')
                    && i + 5 < len
                    && (bytes[i..i + 5].eq_ignore_ascii_case(b"data-")
                        || bytes[i..i + 5].eq_ignore_ascii_case(b"aria-"))
                {
                    let mut j = i + 5;
                    while j < len {
                        let c = bytes[j];
                        if c.is_ascii_alphanumeric() || c == b'-' || c == b'_' || c >= 0x80 {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if j > i + 5 {
                        lower.clear();
                        if let Ok(s) = std::str::from_utf8(&bytes[i..j]) {
                            for ch in s.chars() {
                                lower.push(ch.to_ascii_lowercase());
                            }
                            out.insert(pyro_dom::dom::attr_name_hash(&lower));
                        }
                    }
                    i = j;
                    continue;
                }
                i += 1;
            }
            true
        };
        for owner in style.sheet_owners() {
            if let Some(text) = style.sheet_text(dom, owner) {
                if !scan_css(text) {
                    return None;
                }
            } else {
                let text = dom.child_text_content(owner);
                if !scan_css(&text) {
                    return None;
                }
            }
        }
        if style.has_adopted() {
            for (_, text) in style.adopted_sheets(style.document()) {
                if !scan_css(&text) {
                    return None;
                }
            }
        }
        Some(out)
    }

    /// pyro: the document the geometry renderer's responses are kept for (its loader's
    /// timeline document, else the page's).
    fn resource_document(&self) -> String {
        self.loader.borrow().as_ref().map(|loader| format!("{}:{}", loader.document(), loader.bodies().policy_revision())).unwrap_or_default()
    }

    /// Snapshot metadata without building a `RenderTree` (`Vec<RenderNode>`), for zero-copy
    /// direct mirror construction via `Dom::visit_render_tree`.
    fn snapshot_header(&self, dom: &Dom, style: &StyleEngine) -> Option<(Snapshot, BaseUrl)> {
        let doc = style.document();
        let base = self.document_base(dom, doc);
        let location = dom.document_url_parsed(doc).ok().flatten().map_or("", url::Url::as_str);
        let quirks_mode = dom.is_quirks_mode(doc);
        let limited_quirks_mode = dom.is_limited_quirks_mode(doc);
        *self.snapshot_base.borrow_mut() = (base.text.clone(), location.to_owned());
        self.snapshot_quirks.set((quirks_mode, limited_quirks_mode));
        self.snapshot_adopted_version.set(style.adopted_version());
        let v = style.viewport();
        let dom_frames = dom.frame_table(doc);
        let frames = if dom_frames.entries.is_empty() {
            self.had_frames.set(false);
            std::sync::Arc::new(pyro_render::FrameTableData { nonce: dom_frames.nonce, entries: Default::default() })
        } else {
            self.had_frames.set(true);
            frame_table(dom_frames)
        };
        let hovered = dom.hovered_render_key(doc);
        let focused = dom.focused(doc).ok().flatten().map(pyro_dom::snapshot::render_key);
        let snap = Snapshot {
            raster_budget: dom.document_data(doc).ok()?.raster_budget.clone(),
            frames,
            html: String::new(),
            document_url: (!location.is_empty() && location != base.text).then(|| location.to_owned()),
            base_url: base.text.clone(),
            sheets: HashMap::new(),
            width: v.width,
            height: v.height,
            device_scale_factor: v.device_scale_factor,
            dark: v.color_scheme == pyro_dom::media::ColorScheme::Dark,
            print: v.print,
            input: pyro_render::InputCapabilities {
                pointer: match v.pointer {
                    pyro_dom::media::Pointer::None => pyro_render::Pointer::None,
                    pyro_dom::media::Pointer::Fine => pyro_render::Pointer::Fine,
                    pyro_dom::media::Pointer::Coarse => pyro_render::Pointer::Coarse,
                },
                hover: v.hover,
            },
            scroll_x: 0.0,
            media_environment: pyro_render::media_environment(v),
            scroll_y: 0.0,
            resource_scope: format!("geometry-{}-{}", self.page, self.resource_document()),
            live: Some(Live {
                page: self.page,
                tree: Arc::new(Tree::default()),
                clip: None,
                interaction: Some((hovered, focused)),
            }),
            background: None,
            canvases: Vec::new(),
            element_scroll: None,
            sticky_offsets: None,
            scroll_targets: None,
            popover_anchors: dom.popover_anchor_keys(),
            canvas_drawn_transforms: Vec::new(),
            animations: None,
            frame_animations: Vec::new(),
            transition_frames: Vec::new(),
            paint_worklets: Vec::new(),
            layout_worklets: Vec::new(),
            frame_layout_worklets: Vec::new(),
            content_visibility: None,
            xml_document: dom.is_xml_document(style.document()),
            iso_8859_8: dom.is_iso_8859_8(style.document()),
            charset: Some(dom.charset(style.document()).to_owned()),
            quirks_mode,
            limited_quirks_mode,
            frame_margin_width: dom.frame_margins(style.document()).0,
            frame_margin_height: dom.frame_margins(style.document()).1,
            vertical_scroll_disabled: dom.vertical_scroll_disabled(style.document()),
            navigation_urls: dom.navigation_urls().clone(),
            active: dom.activated(style.document()).map(pyro_dom::snapshot::render_key),
            visited_urls: Vec::new(),
            focus_visible: dom.focus_visible(style.document()),
            content_language: dom.content_language(style.document()).map(str::to_owned),
            registered_properties: style
                .registered_properties()
                .iter()
                .map(|p| (p.name.clone(), p.syntax.clone(), p.inherits, p.initial_value.clone()))
                .collect(),
            selection: None,
            highlights: Vec::new(),
            control_selection: None,
            selected_replaced: Vec::new(),
            highlighted_replaced: Vec::new(),
            caret: None,
            url_target: dom.url_target_element(style.document()).map(pyro_dom::snapshot::render_key),
            image_time_ms: 0.0,
            image_anim_times: Vec::new(),
            video_cues: Vec::new(),
            frame_video_cues: Vec::new(),
            delta: None,
        };
        Some((snap, base))
    }

    /// Helper to update canvas placeholders only when they change or transition to empty.
    fn sync_canvas_placeholders(&self, r: &mut Renderer, dom: &Dom) {
        let sizes = dom.canvas_placeholder_sizes();
        let mut last = self.last_canvas_placeholders.borrow_mut();
        if sizes.is_empty() && last.is_empty() {
            return;
        }
        if *last != sizes {
            r.set_canvas_placeholders(self.page, &sizes);
            *last = sizes;
        }
    }

    /// Reads the page's current interaction state from `dom`.
    fn read_interaction_states(dom: &Dom, style: &StyleEngine) -> pyro_render::InteractionStates {
        let doc = style.document();
        pyro_render::InteractionStates {
            hovered: dom.hovered_render_key(doc),
            focused: dom.focused(doc).ok().flatten().map(pyro_dom::snapshot::render_key),
            active: dom.activated(doc).map(pyro_dom::snapshot::render_key),
            focus_visible: dom.focus_visible(doc),
            vertical_scroll_disabled: dom.vertical_scroll_disabled(doc),
            navigation_urls: dom.navigation_urls().clone(),
            marker_group: dom.marker_focus(doc).map(|(owner, ring)| (pyro_dom::snapshot::render_key(owner), ring)),
            cv_selection: dom
                .selection_nodes()
                .map(|(first, last)| (pyro_dom::snapshot::render_key(first), pyro_dom::snapshot::render_key(last))),
        }
    }

    /// Stages interaction state before `sync_document` when it has changed so
    /// delta/fast/rebuild syncs apply it before `doc.resolve`.
    fn stage_interaction(&self, dom: &Dom, style: &StyleEngine, style_only: bool) -> StagedInteraction {
        let doc = style.document();
        let track = style.track_style_changes();
        let need_track = self.last_track_style_changes.get() != Some(track);
        let hovered = dom.hovered_render_key(doc);
        let focused = dom.focused(doc).ok().flatten().map(pyro_dom::snapshot::render_key);
        let active = dom.activated(doc).map(pyro_dom::snapshot::render_key);
        let focus_visible = dom.focus_visible(doc);
        let vertical_scroll_disabled = dom.vertical_scroll_disabled(doc);
        let nav_urls_ref = dom.navigation_urls();
        let marker_group = dom.marker_focus(doc).map(|(owner, ring)| (pyro_dom::snapshot::render_key(owner), ring));
        // pyro: what the selection holds relevant to the user (`content-visibility: auto`).
        let selection = dom
            .selection_nodes()
            .map(|(first, last)| (pyro_dom::snapshot::render_key(first), pyro_dom::snapshot::render_key(last)));
        if !self.uses_scroll_markers.get() {
            if let Some(prev) = self.last_interaction.borrow().as_ref() {
                if prev.hovered == hovered
                    && prev.focused == focused
                    && prev.active == active
                    && prev.focus_visible == focus_visible
                    && prev.vertical_scroll_disabled == vertical_scroll_disabled
                    && prev.navigation_urls == *nav_urls_ref
                    && prev.marker_group == marker_group
                    && prev.selection == selection
                    && (!prev.style_only || style_only)
                {
                    if need_track {
                        RENDERER.with(|r| {
                            if let Ok(mut r) = r.try_borrow_mut() {
                                if let Some(r) = r.as_mut() {
                                    r.set_track_style_changes(self.page, track);
                                    self.last_track_style_changes.set(Some(track));
                                }
                            }
                        });
                    }
                    return StagedInteraction::Unchanged;
                }
            }
        }
        let navigation_urls = nav_urls_ref.clone();
        let states = pyro_render::InteractionStates {
            hovered,
            focused,
            active,
            focus_visible,
            vertical_scroll_disabled,
            navigation_urls: navigation_urls.clone(),
            marker_group,
            cv_selection: selection,
        };
        let staged = RENDERER.with(|r| {
            let Ok(mut r) = r.try_borrow_mut() else { return false };
            let Some(r) = r.as_mut() else { return false };
            if need_track {
                r.set_track_style_changes(self.page, track);
                self.last_track_style_changes.set(Some(track));
            }
            r.stage_interaction_states(self.page, states);
            true
        });
        if staged {
            StagedInteraction::Staged(InteractionState {
                hovered,
                focused,
                active,
                focus_visible,
                vertical_scroll_disabled,
                navigation_urls,
                marker_group,
                selection,
                style_only,
            })
        } else {
            StagedInteraction::NoRenderer
        }
    }

    /// Completes interaction state synchronization after `sync_document` when
    /// it was not already fused before `doc.resolve`, and syncs scroll target
    /// states back to `dom`.
    fn finish_interaction(
        &self,
        dom: &Dom,
        style: &StyleEngine,
        style_only: bool,
        just_resolved_full: bool,
        staged: StagedInteraction,
    ) {
        let doc = style.document();
        match staged {
            StagedInteraction::Unchanged => {
                if just_resolved_full {
                    if let Some(prev) = self.last_interaction.borrow_mut().as_mut() {
                        prev.style_only = false;
                    }
                }
            }
            StagedInteraction::Staged(mut next_cache) => {
                RENDERER.with(|r| {
                    if let Ok(mut r) = r.try_borrow_mut() {
                        if let Some(r) = r.as_mut() {
                            let has_cv_auto = r.has_content_visibility_auto(self.page);
                            dom.set_selection_tracked(has_cv_auto);
                            if let Some(states) = r.take_staged_interaction(self.page) {
                                r.set_focused_scroll_group(self.page, states.marker_group);
                                r.set_content_visibility_selection(self.page, states.cv_selection);
                                r.set_interaction_states(
                                    self.page,
                                    states.hovered,
                                    states.focused,
                                    states.active,
                                    states.focus_visible,
                                    states.vertical_scroll_disabled,
                                    states.navigation_urls,
                                    style_only,
                                );
                                self.had_incremental_sync.set(true);
                            }
                            if just_resolved_full {
                                next_cache.style_only = false;
                            }
                            *self.last_interaction.borrow_mut() = Some(next_cache);
                            let uses_markers = r.uses_scroll_markers(self.page);
                            self.uses_scroll_markers.set(uses_markers);
                            if uses_markers {
                                let target_states = r.scroll_target_states(self.page);
                                dom.set_scroll_target_states(
                                    doc,
                                    target_states
                                        .into_iter()
                                        .filter_map(|(key, bits)| Some((pyro_dom::geometry::node_of(dom, key)?, bits))),
                                );
                            }
                        }
                    }
                });
            }
            StagedInteraction::NoRenderer => {
                RENDERER.with(|r| {
                    if let Ok(mut r) = r.try_borrow_mut() {
                        if let Some(r) = r.as_mut() {
                            let has_cv_auto = r.has_content_visibility_auto(self.page);
                            dom.set_selection_tracked(has_cv_auto);
                            let states = Self::read_interaction_states(dom, style);
                            if states.marker_group.is_some() || (states.cv_selection.is_some() && has_cv_auto) {
                                r.set_focused_scroll_group(self.page, states.marker_group);
                                r.set_content_visibility_selection(self.page, states.cv_selection);
                                r.set_interaction_states(
                                    self.page,
                                    states.hovered,
                                    states.focused,
                                    states.active,
                                    states.focus_visible,
                                    states.vertical_scroll_disabled,
                                    states.navigation_urls.clone(),
                                    style_only,
                                );
                                *self.last_interaction.borrow_mut() = Some(InteractionState {
                                    hovered: states.hovered,
                                    focused: states.focused,
                                    active: states.active,
                                    focus_visible: states.focus_visible,
                                    vertical_scroll_disabled: states.vertical_scroll_disabled,
                                    navigation_urls: states.navigation_urls,
                                    marker_group: states.marker_group,
                                    selection: states.cv_selection,
                                    style_only: if just_resolved_full { false } else { style_only },
                                });
                            }
                            let uses_markers = r.uses_scroll_markers(self.page);
                            self.uses_scroll_markers.set(uses_markers);
                            if uses_markers {
                                let target_states = r.scroll_target_states(self.page);
                                dom.set_scroll_target_states(
                                    doc,
                                    target_states
                                        .into_iter()
                                        .filter_map(|(key, bits)| Some((pyro_dom::geometry::node_of(dom, key)?, bits))),
                                );
                            }
                        }
                    }
                });
            }
        }
    }

    /// pyro: releases the image bodies of requests its document referenced at the last sync and no
    /// longer does (a removed `<img>`, a changed `background-image`). A body it never referenced is
    /// not this layout's to drop: the screenshot renderer, a frame's image document or the
    /// browser's own image load may have put it there (they share the store, bounded per document
    /// and dropped with the document).
    fn retain_referenced_images(&self) {
        let loader = self.loader.borrow();
        let Some(loader) = loader.as_ref() else { return };
        let bodies = loader.bodies();
        if !bodies.has_images() && self.referenced_images.borrow().is_empty() {
            return;
        }
        let last_stamp = self.last_image_owners_stamp.get();
        let Some((stamp, images)) = RENDERER.with(|r| {
            let r = r.try_borrow().ok()?;
            let r = r.as_ref()?;
            let stamp = r.image_owners_stamp(self.page);
            if stamp.is_some() && last_stamp == stamp {
                return None;
            }
            let images = r.referenced_images(self.page)?;
            Some((stamp, images))
        }) else {
            return;
        };
        let document = loader.document();
        let mut current = rustc_hash::FxHashSet::default();
        current.reserve(images.len().saturating_mul(2));
        for (url, options) in images {
            let key = pyro_dom::layout::LayoutBodyKey::new(&document, &url, &request_options(&options), pyro_dom::layout::SubresourceKind::Image);
            current.insert(bodies.effective_key(key.clone()));
            current.insert(key);
        }
        let previous = std::mem::replace(&mut *self.referenced_images.borrow_mut(), current);
        if !previous.is_empty() && bodies.has_images() {
            let current = self.referenced_images.borrow();
            if previous.iter().any(|key| !current.contains(key)) {
                bodies.retain_images(&document, |key| current.contains(key) || !previous.contains(key));
            }
        }
        self.last_image_owners_stamp.set(stamp);
    }

    /// Syncs `dom`/`style` into the Mirror.
    fn sync_document(&self, dom: &Dom, style: &StyleEngine, style_only: bool, force_resolve: bool) -> SyncOutcome {
        let doc = style.document();
        let v = style.viewport();
        let viewport = (
            v.width,
            v.height,
            v.device_scale_factor.to_bits(),
            v.color_scheme == pyro_dom::media::ColorScheme::Dark,
            v.print,
            pyro_render::InputCapabilities {
                pointer: match v.pointer {
                    pyro_dom::media::Pointer::None => pyro_render::Pointer::None,
                    pyro_dom::media::Pointer::Fine => pyro_render::Pointer::Fine,
                    pyro_dom::media::Pointer::Coarse => pyro_render::Pointer::Coarse,
                },
                hover: v.hover,
            },
            pyro_render::media_environment(v),
            v.classic_scrollbars.unwrap_or_else(pyro_render::default_classic_scrollbars),
        );
        let now = (dom.version(), style.observation_stamp(dom).1, viewport, style.invalidations());
        let last = self.synced.replace(Some(now));
        let prev_style_only = self.last_style_only.get();

        // Fast short-circuit for inert `data-*`/`aria-*` attribute mutations that no stylesheet
        // references: skip `fast_dom_changes`, `sync_dom_fast`, and `doc.resolve(0.0)` entirely,
        // recording `deferred_inert_version` so any later stylesheet or non-inert sync catches up.
        if let Some((version, generation, vp, invalidations)) = last {
            let vp_changed = vp != viewport;
            let same_media = vp.5 == viewport.5 && vp.6 == viewport.6 && vp.7 == viewport.7;
            let d_inv = now.3.wrapping_sub(invalidations);
            let d_adopted = style.adopted_version().wrapping_sub(self.snapshot_adopted_version.get());
            if version != now.0
                && generation == now.1
                && d_inv == 0
                && d_adopted == 0
                && !vp_changed
                && same_media
                && !force_resolve
                && (!prev_style_only || style_only)
            {
                let location = dom.document_url_parsed(doc).ok().flatten().map_or("", url::Url::as_str);
                let same_base = self.same_snapshot_base(dom, doc, location)
                    && self.snapshot_quirks.get() == (dom.is_quirks_mode(doc), dom.is_limited_quirks_mode(doc));
                if same_base && self.only_inert_data_aria_changes(dom, style, version, now.1) {
                    if self.deferred_inert_version.get().is_none() {
                        self.deferred_inert_version.set(Some(version));
                    }
                    return SyncOutcome::InertSkipped;
                }
            }
        }

        if self.undisplayed_populated.replace(false) {
            self.undisplayed.borrow_mut().clear();
            RENDERER.with(|r| {
                if let Ok(r) = r.try_borrow() {
                    if let Some(r) = r.as_ref() {
                        r.clear_undisplayed(self.page);
                    }
                }
            });
        }
        let track = style.track_style_changes();
        let mut sheets_synced = false;
        // The changes since the last sync, when the journal covers them and
        // neither sheets nor base/media changed: no whole-tree snapshot or diff.
        if let Some((version, generation, vp, invalidations)) = last {
            let d_gen = now.1.wrapping_sub(generation);
            let d_inv = now.3.wrapping_sub(invalidations);
            let now_adopted = style.adopted_version();
            let prev_adopted = self.snapshot_adopted_version.get();
            let d_adopted = now_adopted.wrapping_sub(prev_adopted);
            let vp_changed = vp != viewport;
            let same_media = vp.5 == viewport.5 && vp.6 == viewport.6 && vp.7 == viewport.7;
            let only_known_inv = d_inv == d_adopted.wrapping_add(u64::from(vp_changed));
            // Sheets changed: when only `<style>` texts did (a script
            // appending rules), their texts go with the delta.
            let restyled = if !only_known_inv || !same_media {
                None
            } else if d_gen == d_inv {
                Some(Vec::new())
            } else {
                let r = self.changed_style_sheets(dom, style);
                if r.is_some() {
                    sheets_synced = true;
                }
                r
            };
            let location = dom.document_url_parsed(doc).ok().flatten().map_or("", url::Url::as_str);
            let same_base = self.same_snapshot_base(dom, doc, location)
                && self.snapshot_quirks.get() == (dom.is_quirks_mode(doc), dom.is_limited_quirks_mode(doc));
            let adopted_update: Option<Option<Vec<Rc<str>>>> = if restyled.is_some() && same_base {
                if d_adopted == 0 {
                    Some(None)
                } else if dom.shadow_root_count() == 0 {
                    let prev_len = self.last_doc_adopted.borrow().as_ref().map(Vec::len);
                    prev_len.and_then(|plen| {
                        let next = doc_adopted_sheets(style);
                        (next.len() == plen).then_some(Some(next))
                    })
                } else {
                    None
                }
            } else {
                None
            };
            if let (Some(restyled), Some(adopted_update)) = (restyled, adopted_update) {
                let effective_version = self.deferred_inert_version.get().unwrap_or(version);
                let profiling = pyro_render::profiling::on();
                let no_dom_version_change = effective_version == now.0;

                // Build zero-copy adopted sheet text patches if adopted sheets changed.
                let mut adopted_text_changes: Vec<(u64, Rc<str>)> = Vec::new();
                if let Some(ref next_adopted) = adopted_update {
                    if let Some(prev_adopted_list) = self.last_doc_adopted.borrow().as_ref() {
                        for (i, (prev_text, next_text)) in prev_adopted_list.iter().zip(next_adopted.iter()).enumerate() {
                            if !Rc::ptr_eq(prev_text, next_text) && **prev_text != **next_text {
                                adopted_text_changes.push((adopted_synthetic_text_key(i + 1), next_text.clone()));
                            }
                        }
                    }
                }

                // Quick zero-alloc triage: avoid calling `fast_dom_changes` if the journal contains
                // structural ops that `fast_dom_changes` cannot handle.
                let try_fast = if no_dom_version_change {
                    true
                } else if let Some(mut it) = dom.changes_since(effective_version) {
                    let mut rem_count = 0usize;
                    let mut ins_count = 0usize;
                    let ok = it.all(|c| match c {
                        pyro_dom::dom::Change::Pseudo
                        | pyro_dom::dom::Change::Text(_)
                        | pyro_dom::dom::Change::Attr(_, _, _) => true,
                        pyro_dom::dom::Change::Removed(_, _, _) => {
                            rem_count += 1;
                            true
                        }
                        pyro_dom::dom::Change::Inserted(_, _) => {
                            ins_count += 1;
                            ins_count <= rem_count
                        }
                        _ => false,
                    });
                    ok && rem_count == ins_count
                } else {
                    false
                };

                // Zero-copy fast path for in-place text edits, plain-element attribute
                // mutations, `<style>` CSSOM text edits, in-place document `adoptedStyleSheets`
                // updates, viewport changes, and interaction-only syncs.
                let fast = if !try_fast {
                    None
                } else if no_dom_version_change {
                    Some(Vec::new())
                } else {
                    let t = profiling.then(Instant::now);
                    let f = dom.fast_dom_changes(doc, effective_version);
                    if let Some(t) = t {
                        SNAPSHOT_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    }
                    f
                };
                if let Some(mut changes) = fast {
                    // Track if any mutated `style` attribute contains `attr(`.
                    if !self.has_inline_attr_fn.get() {
                        for c in &changes {
                            if let pyro_dom::snapshot::FastDomChange::PlainElementAttrs { attrs, .. } = c {
                                if attrs.iter().any(|a| &*a.name.local == "style" && contains_attr_fn(&a.value)) {
                                    self.has_inline_attr_fn.set(true);
                                    break;
                                }
                            }
                        }
                    }
                    let style_texts: Vec<(u64, std::borrow::Cow<'_, str>)> = restyled
                        .iter()
                        .map(|&owner| {
                            let key = pyro_dom::snapshot::render_key(owner) | pyro_dom::snapshot::SYNTHETIC_TEXT;
                            let text = match style.sheet_text(dom, owner) {
                                Some(t) => std::borrow::Cow::Borrowed(t),
                                None => dom.child_text_content(owner),
                            };
                            (key, text)
                        })
                        .collect();
                    for (key, text) in &style_texts {
                        changes.push(pyro_dom::snapshot::FastDomChange::Text { key: *key, text: text.as_ref() });
                    }
                    for (key, text) in &adopted_text_changes {
                        changes.push(pyro_dom::snapshot::FastDomChange::Text { key: *key, text: text.as_ref() });
                    }
                    let anchors = dom.popover_anchor_keys();
                    let anchors_changed = {
                        let last_a = self.last_popover_anchors.borrow();
                        !(anchors.is_empty() && last_a.is_empty()) && *last_a != anchors
                    };
                    let canvas_changed = {
                        let sizes = dom.canvas_placeholder_sizes();
                        let last_c = self.last_canvas_placeholders.borrow();
                        !(sizes.is_empty() && last_c.is_empty()) && *last_c != sizes
                    };
                    if changes.is_empty()
                        && !vp_changed
                        && !force_resolve
                        && (!prev_style_only || style_only)
                        && !anchors_changed
                        && !canvas_changed
                    {
                        self.deferred_inert_version.set(None);
                        if let Some(next_adopted) = adopted_update {
                            self.snapshot_adopted_version.set(now_adopted);
                            *self.last_doc_adopted.borrow_mut() = Some(next_adopted);
                        }
                        CALLS.fetch_add(1, Ordering::Relaxed);
                        TOTAL_CALLS.fetch_add(1, Ordering::Relaxed);
                        DELTAS.fetch_add(1, Ordering::Relaxed);
                        return SyncOutcome::Incremental { resolved_full: false };
                    }
                    let dpr = v.device_scale_factor;
                    let has_mutations = !changes.is_empty() || vp_changed;
                    let timings = RENDERER.with(|r| {
                        let mut r = r.try_borrow_mut().ok()?;
                        let r = r.as_mut()?;
                        guarded(r, self.page, |r| {
                            if self.last_track_style_changes.get() != Some(track) {
                                r.set_track_style_changes(self.page, track);
                                self.last_track_style_changes.set(Some(track));
                            }
                            self.sync_canvas_placeholders(r, dom);
                            r.sync_dom_fast(
                                self.page,
                                &changes,
                                (viewport.0, viewport.1, dpr, viewport.3, viewport.4),
                                style_only,
                                &anchors,
                            )
                            .ok()
                        })
                    });
                    if let Some(t) = timings {
                        self.deferred_inert_version.set(None);
                        self.last_style_only.set(style_only);
                        if has_mutations {
                            self.had_incremental_sync.set(true);
                        }
                        if anchors_changed {
                            *self.last_popover_anchors.borrow_mut() = anchors;
                        }
                        if let Some(next_adopted) = adopted_update {
                            self.snapshot_adopted_version.set(now_adopted);
                            *self.last_doc_adopted.borrow_mut() = Some(next_adopted);
                        }
                        CALLS.fetch_add(1, Ordering::Relaxed);
                        TOTAL_CALLS.fetch_add(1, Ordering::Relaxed);
                        DELTAS.fetch_add(1, Ordering::Relaxed);
                        if profiling {
                            LAYOUT_NS.fetch_add((t.fetch + t.layout).as_nanos() as u64, Ordering::Relaxed);
                        }
                        return SyncOutcome::Incremental { resolved_full: !style_only };
                    }
                }
                let no_dom_changes = no_dom_version_change && restyled.is_empty();
                let ops = if no_dom_changes {
                    let mut ops = Vec::with_capacity(adopted_text_changes.len());
                    for (key, text) in &adopted_text_changes {
                        ops.push(pyro_dom::snapshot::DeltaOp::Node {
                            key: *key,
                            kind: pyro_dom::snapshot::RenderNodeKind::Text(text.to_string()),
                        });
                    }
                    Some(ops)
                } else {
                    let t = profiling.then(Instant::now);
                    let base = self.document_base(dom, doc);
                    let delta = {
                        let (style_text, stylesheet_href) = Self::render_opts(dom, style, base.parsed.as_ref(), None);
                        let adopted = |scope: NodeId| style.adopted_sheets(scope);
                        let opts = RenderHtml {
                            style_text: &style_text,
                            stylesheet_href: &stylesheet_href,
                            mark: None,
                            adopted: style.has_adopted().then_some(&adopted as _),
                        };
                        dom.render_delta_light(doc, effective_version, &opts).map(|mut delta| {
                            delta.ops.extend(restyled.iter().filter_map(|&owner| dom.render_style_text(owner, &opts)));
                            for (key, text) in &adopted_text_changes {
                                delta.ops.push(pyro_dom::snapshot::DeltaOp::Node {
                                    key: *key,
                                    kind: pyro_dom::snapshot::RenderNodeKind::Text(text.to_string()),
                                });
                            }
                            delta
                        })
                    };
                    if let Some(t) = t {
                        SNAPSHOT_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    }
                    delta.map(|d| d.ops)
                };
                if let Some(ops) = ops {
                    if !self.has_inline_attr_fn.get() && ops_has_inline_attr_fn(&ops) {
                        self.has_inline_attr_fn.set(true);
                    }
                    let frames = if no_dom_changes || !ops_touches_frame(&ops) {
                        None
                    } else {
                        let dom_frames = dom.frame_table(doc);
                        if dom_frames.entries.is_empty() && !self.had_frames.get() {
                            None
                        } else {
                            self.had_frames.set(!dom_frames.entries.is_empty());
                            Some(frame_table(dom_frames))
                        }
                    };
                    let anchors = dom.popover_anchor_keys();
                    let anchors_changed = {
                        let last_a = self.last_popover_anchors.borrow();
                        !(anchors.is_empty() && last_a.is_empty()) && *last_a != anchors
                    };
                    let dpr = v.device_scale_factor;
                    let has_mutations = !ops.is_empty() || vp_changed;
                    let timings = RENDERER.with(|r| {
                        let mut r = r.try_borrow_mut().ok()?;
                        let r = r.as_mut()?;
                        guarded(r, self.page, |r| {
                            if self.last_track_style_changes.get() != Some(track) {
                                r.set_track_style_changes(self.page, track);
                                self.last_track_style_changes.set(Some(track));
                            }
                            // pyro: the frame elements of the delta name entries of this table.
                            if let Some(frames) = frames.as_ref() {
                                r.set_frame_table(self.page, frames.clone());
                            }
                            self.sync_canvas_placeholders(r, dom);
                            r.sync_delta_with_anchors(
                                self.page,
                                &ops,
                                (viewport.0, viewport.1, dpr, viewport.3, viewport.4),
                                style_only,
                                &anchors,
                            )
                            .ok()
                        })
                    });
                    if let Some(t) = timings {
                        self.deferred_inert_version.set(None);
                        self.last_style_only.set(style_only);
                        if has_mutations {
                            self.had_incremental_sync.set(true);
                        }
                        if anchors_changed {
                            *self.last_popover_anchors.borrow_mut() = anchors;
                        }
                        if let Some(next_adopted) = adopted_update {
                            self.snapshot_adopted_version.set(now_adopted);
                            *self.last_doc_adopted.borrow_mut() = Some(next_adopted);
                        }
                        CALLS.fetch_add(1, Ordering::Relaxed);
                        TOTAL_CALLS.fetch_add(1, Ordering::Relaxed);
                        DELTAS.fetch_add(1, Ordering::Relaxed);
                        if profiling {
                            LAYOUT_NS.fetch_add((t.fetch + t.layout).as_nanos() as u64, Ordering::Relaxed);
                        }
                        return SyncOutcome::Incremental { resolved_full: !style_only };
                    }
                }
            }
        }
        let need_sheets = match last {
            None => true,
            Some((_, generation, _, invalidations)) => {
                !sheets_synced && now.1.wrapping_sub(generation) != now.3.wrapping_sub(invalidations)
            }
        };
        if need_sheets {
            *self.sheets.borrow_mut() = Self::sheet_hashes(dom, style);
        }
        let prev_had_marker_or_sel = self
            .last_interaction
            .borrow_mut()
            .take()
            .is_some_and(|p| p.marker_group.is_some() || p.selection.is_some());
        *self.last_doc_adopted.borrow_mut() = (dom.shadow_root_count() == 0).then(|| doc_adopted_sheets(style));
        let fetcher = self.fetcher.borrow().clone();
        let Some((snap, base)) = self.snapshot_header(dom, style) else {
            return SyncOutcome::Incremental { resolved_full: false };
        };
        let mut found_inline_attr_fn = false;
        let result = RENDERER.with(|r| {
            let mut r = r.try_borrow_mut().ok()?;
            let r = r.get_or_insert_with(new_layout_renderer);
            let had_mirror_before = r.has_mirror(self.page);
            if had_mirror_before && self.last_track_style_changes.get() != Some(track) {
                r.set_track_style_changes(self.page, track);
            }
            let t = guarded(r, self.page, |r| {
                r.set_page_classic_scrollbars(self.page, v.classic_scrollbars);
                self.sync_canvas_placeholders(r, dom);
                let mut visit_fn = |cb: &mut dyn FnMut(pyro_dom::snapshot::VisitNode<'_>)| {
                    let t = pyro_render::profiling::on().then(Instant::now);
                    let sheets = RefCell::new(HashMap::new());
                    {
                        let (style_text, stylesheet_href) = Self::render_opts(dom, style, base.parsed.as_ref(), Some(&sheets));
                        let adopted = |scope: NodeId| style.adopted_sheets(scope);
                        let opts = RenderHtml {
                            style_text: &style_text,
                            stylesheet_href: &stylesheet_href,
                            mark: None,
                            adopted: style.has_adopted().then_some(&adopted as _),
                        };
                        let mut wrapped_cb = |vn: pyro_dom::snapshot::VisitNode<'_>| {
                            if !found_inline_attr_fn {
                                if let pyro_dom::snapshot::VisitNode::Element { attrs, .. } = &vn {
                                    if attrs.iter().any(|a| &*a.name.local == "style" && contains_attr_fn(&a.value)) {
                                        found_inline_attr_fn = true;
                                    }
                                }
                            }
                            cb(vn);
                        };
                        let _ = dom.visit_render_tree(doc, &opts, &mut wrapped_cb);
                    }
                    if let Some(t) = t {
                        SNAPSHOT_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    }
                    sheets.into_inner()
                };
                if style_only {
                    r.sync_style_direct(&snap, &fetcher, &mut visit_fn).ok()
                } else {
                    r.sync_layout_direct(&snap, &fetcher, &mut visit_fn).ok()
                }
            })?;
            r.set_track_style_changes(self.page, track);
            self.last_track_style_changes.set(Some(track));
            self.had_incremental_sync.set(had_mirror_before);
            let has_cv_auto = r.has_content_visibility_auto(self.page);
            let uses_markers = r.uses_scroll_markers(self.page);
            Some((t, has_cv_auto, uses_markers))
        });
        if let Some((t, has_cv_auto, uses_markers)) = result {
            self.has_inline_attr_fn.set(found_inline_attr_fn);
            self.deferred_inert_version.set(None);
            self.last_style_only.set(style_only);
            self.last_image_owners_stamp.set(None);
            *self.last_popover_anchors.borrow_mut() = snap.popover_anchors;
            dom.set_selection_tracked(has_cv_auto);
            self.uses_scroll_markers.set(uses_markers);
            let marker_group = dom.marker_focus(doc).map(|(owner, ring)| (pyro_dom::snapshot::render_key(owner), ring));
            let selection = dom
                .selection_nodes()
                .map(|(first, last)| (pyro_dom::snapshot::render_key(first), pyro_dom::snapshot::render_key(last)));
            let interaction_synced =
                !uses_markers && !prev_had_marker_or_sel && marker_group.is_none() && selection.is_none();
            if interaction_synced {
                let (hovered, focused) = snap.live.as_ref().and_then(|l| l.interaction).unwrap_or((None, None));
                *self.last_interaction.borrow_mut() = Some(InteractionState {
                    hovered,
                    focused,
                    active: snap.active,
                    focus_visible: snap.focus_visible,
                    vertical_scroll_disabled: snap.vertical_scroll_disabled,
                    navigation_urls: snap.navigation_urls,
                    marker_group: None,
                    selection: None,
                    style_only,
                });
            }
            CALLS.fetch_add(1, Ordering::Relaxed);
            TOTAL_CALLS.fetch_add(1, Ordering::Relaxed);
            if pyro_render::profiling::on() {
                LAYOUT_NS.fetch_add((t.fetch + t.layout).as_nanos() as u64, Ordering::Relaxed);
            }
            return SyncOutcome::Full { resolved_full: !style_only };
        }
        self.reset_mirror_tracking();
        SyncOutcome::Incremental { resolved_full: false }
    }
}

enum StagedInteraction {
    /// Interaction state is unchanged since last sync.
    Unchanged,
    /// Interaction state was staged in the renderer before `sync_document`.
    Staged(InteractionState),
    /// Renderer was not yet initialized when staging was attempted.
    NoRenderer,
}

enum SyncOutcome {
    /// Inert `data-*`/`aria-*` short-circuit: Mirror was untouched.
    InertSkipped,
    /// Incremental sync completed (or no-op); `resolved_full` is true if full layout resolved.
    Incremental { resolved_full: bool },
    /// Full snapshot sync completed.
    Full { resolved_full: bool },
}

#[inline]
fn contains_attr_fn(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 5 && b.windows(5).any(|w| w.eq_ignore_ascii_case(b"attr("))
}

fn ops_has_inline_attr_fn(ops: &[pyro_dom::snapshot::DeltaOp]) -> bool {
    let kind_has = |kind: &pyro_dom::snapshot::RenderNodeKind| match kind {
        pyro_dom::snapshot::RenderNodeKind::Element { attrs, .. } => {
            attrs.iter().any(|(name, value)| &*name.local == "style" && contains_attr_fn(value))
        }
        pyro_dom::snapshot::RenderNodeKind::Text(_) => false,
    };
    ops.iter().any(|op| match op {
        pyro_dom::snapshot::DeltaOp::Node { kind, .. } => kind_has(kind),
        pyro_dom::snapshot::DeltaOp::Children { nodes, .. } => nodes.iter().any(|n| kind_has(&n.kind)),
    })
}

/// Deduplicated non-empty `adoptedStyleSheets` texts for `style.document()`, matching
/// `Dom::push_adopted` emission order.
fn doc_adopted_sheets(style: &StyleEngine) -> Vec<Rc<str>> {
    if !style.has_adopted() {
        return Vec::new();
    }
    let list = style.adopted_sheets(style.document());
    let mut out = Vec::with_capacity(list.len());
    for (i, (id, text)) in list.iter().enumerate() {
        if !text.is_empty() && !list[i + 1..].iter().any(|(later, _)| later == id) {
            out.push(text.clone());
        }
    }
    out
}

/// Render key of the synthetic `<style>` text child of the `n`-th (1-indexed) emitted adopted sheet.
#[inline]
fn adopted_synthetic_text_key(n: usize) -> u64 {
    ((1u64 << 62) | n as u64) | pyro_dom::snapshot::SYNTHETIC_TEXT
}

/// Whether `ops` touches any frame element (`<iframe>`, `<frame>`, `<object>`, `<embed>`) whose
/// `FrameTable` entry may need refreshing.
fn ops_touches_frame(ops: &[pyro_dom::snapshot::DeltaOp]) -> bool {
    let is_frame_kind = |kind: &pyro_dom::snapshot::RenderNodeKind| match kind {
        pyro_dom::snapshot::RenderNodeKind::Element { name, .. } => {
            matches!(&*name.local, "iframe" | "frame" | "object" | "embed")
        }
        pyro_dom::snapshot::RenderNodeKind::Text(_) => false,
    };
    ops.iter().any(|op| match op {
        pyro_dom::snapshot::DeltaOp::Node { kind, .. } => is_frame_kind(kind),
        pyro_dom::snapshot::DeltaOp::Children { nodes, .. } => nodes.iter().any(|n| is_frame_kind(&n.kind)),
    })
}

fn new_layout_renderer() -> Renderer {
    let mut r = Renderer::new();
    r.set_defer_failed_subresources(true);
    r
}

/// Runs a sync of `page`'s persistent document; a panic drops that document (it may be half
/// updated, for example a table missing its context) so that the next sync builds it afresh,
/// instead of every later layout query of the page failing.
fn guarded<T>(r: &mut Renderer, page: u64, f: impl FnOnce(&mut Renderer) -> Option<T>) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut *r))).unwrap_or_else(|_| {
        r.forget_document(page);
        None
    })
}

impl BlitzGeometry {
    /// Each style sheet's owner, whether it is a `<style>`, and its text's
    /// revision: loader and CSSOM texts are not copied or hashed again.
    fn sheet_hashes(dom: &Dom, style: &StyleEngine) -> Vec<(NodeId, bool, u64)> {
        style
            .sheet_owners()
            .into_iter()
            .map(|owner| {
                let is_style = dom
                    .node(owner)
                    .ok()
                    .and_then(|n| n.element())
                    .is_some_and(|e| e.is_html() && &*e.name.local == "style");
                (owner, is_style, style.sheet_revision(dom, owner).unwrap_or_default())
            })
            .collect()
    }

    /// The `<style>` elements whose sheet text changed since the last sync,
    /// when nothing else about the sheets did (`None`: sync the whole tree).
    /// Sheets added or removed with their elements come with the delta.
    fn changed_style_sheets(&self, dom: &Dom, style: &StyleEngine) -> Option<Vec<NodeId>> {
        let now = Self::sheet_hashes(dom, style);
        let mut last = self.sheets.borrow_mut();
        let mut changed = Vec::new();
        if last.len() == now.len() && last.iter().zip(&now).all(|(a, b)| a.0 == b.0) {
            for (&(owner, is_style, hash), &(_, _, old)) in now.iter().zip(last.iter()) {
                if old != hash {
                    if is_style {
                        changed.push(owner);
                    } else {
                        return None;
                    }
                }
            }
            *last = now;
            return Some(changed);
        }
        let mut prev_map: rustc_hash::FxHashMap<NodeId, (bool, u64)> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(last.len(), Default::default());
        for &(owner, is_style, hash) in last.iter() {
            prev_map.insert(owner, (is_style, hash));
        }
        for &(owner, is_style, hash) in &now {
            match prev_map.remove(&owner) {
                Some((_, old)) if old == hash => {}
                Some(_) if is_style => changed.push(owner),
                Some(_) => return None,
                None if is_style => {
                    // An owner can already be in the render tree before its sheet is registered.
                    // Its first CSSOM edit supplies new text without a DOM mutation.
                    if style.sheet_text(dom, owner).is_some() {
                        changed.push(owner);
                    }
                }
                None => return None,
            }
        }
        if prev_map.values().any(|&(is_style, _)| !is_style) {
            return None;
        }
        *last = now;
        Some(changed)
    }

    fn sync_inner(&self, dom: &Dom, style: &StyleEngine, style_only: bool) {
        let told_scroll = self.scroll_stale.replace(false);
        let was_scroll_layout_stale = self.scroll_layout_stale.get();
        if style_only {
            if told_scroll {
                self.scroll_layout_stale.set(true);
            }
        } else {
            self.scroll_layout_stale.set(false);
        }
        let was_mirror_dirty = self.mirror_dirty.replace(false);
        let resources = self.arrivals();
        let prev_resources = self.resources.replace(resources);
        let mut rebuild = false;
        let mut resources_handled = false;
        if prev_resources != resources {
            if style_only {
                self.scroll_layout_stale.set(true);
            }
            // `u64::MAX` signals that the sub-resource loader itself changed
            // (navigation/swap), which requires a fresh document. For normal
            // image/font arrivals, deliver them incrementally into the existing
            // `BaseDocument` instead of tearing down Stylo/Parley/Taffy state.
            let handled = if prev_resources != u64::MAX {
                let fetcher = self.fetcher.borrow().clone();
                RENDERER.with(|r| {
                    r.try_borrow_mut()
                        .ok()
                        .and_then(|mut r| r.as_mut().map(|r| r.retry_pending_resources(self.page, &fetcher)))
                        .unwrap_or(false)
                })
            } else {
                false
            };
            if handled {
                resources_handled = true;
                self.had_incremental_sync.set(true);
            } else {
                rebuild = true;
                RENDERER.with(|r| {
                    if let Ok(mut r) = r.try_borrow_mut() {
                        if let Some(r) = r.as_mut() {
                            // (The page lives on: its scroll offsets stay for the new document.)
                            r.forget_document(self.page);
                        }
                    }
                });
                self.reset_mirror_tracking();
            }
        }
        // Told before every sync, so the first restyle after the engine
        // learns to track (and the first sync, which creates the document)
        // records what it replaces. Interaction state is staged before
        // `sync_document` when changed so delta/fast/rebuild syncs apply it
        // before `doc.resolve`.
        let staged = self.stage_interaction(dom, style, style_only);
        // The page's animated values now, sampled at this sync.
        let mut anim_sent = false;
        if let Some(frame) = style.take_animation_frame() {
            anim_sent = true;
            let frame = Arc::new(animation_frame(&frame));
            // The document's first sync makes the renderer (`sync_document`).
            RENDERER.with(|r| {
                if let Ok(mut r) = r.try_borrow_mut() {
                    r.get_or_insert_with(new_layout_renderer).set_animations(self.page, frame);
                }
            });
            self.had_incremental_sync.set(true);
        }
        pyro_render::set_custom_layout_bridge(pyro_dom::custom_layout::has_custom_layout_host());
        let force_resolve =
            told_scroll || (!style_only && was_scroll_layout_stale) || resources_handled || anim_sent || was_mirror_dirty;
        let t = (rebuild && profile::on()).then(Instant::now);
        let outcome = self.sync_document(dom, style, style_only, force_resolve);
        if let Some(t) = t {
            profile::add(1, t.elapsed());
        }
        let (just_resolved_full, should_retain) = match outcome {
            SyncOutcome::InertSkipped => (false, false),
            SyncOutcome::Incremental { resolved_full } => (resolved_full, true),
            SyncOutcome::Full { resolved_full } => (resolved_full, true),
        };
        self.finish_interaction(dom, style, style_only, just_resolved_full, staged);
        if should_retain {
            self.retain_referenced_images();
        }
    }

    fn element_box_inner(&self, key: u64) -> Option<ExternalBox> {
        let t = pyro_render::profiling::on().then(Instant::now);
        let b = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_box(self.page, key));
        if let Some(t) = t {
            READ_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        if b.is_some_and(|b| b.width == 0.0 || b.height == 0.0) && geometry_debug() {
            let what = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.describe_element(self.page, key));
            eprintln!("pyro-geometry: empty box {b:?}\n  {}", what.unwrap_or_default());
        }
        b.map(external)
    }

    fn geometry_inner(&self) -> Option<ExternalGeometry> {
        let out = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.page_layout(self.page))?;
        READ_NS.fetch_add(out.timings.scene.as_nanos() as u64, Ordering::Relaxed);
        Some(ExternalGeometry {
            boxes: out.boxes.into_iter().map(|(k, b)| (k, external(b))).collect(),
            sticky: out.sticky.into_iter().map(|(k, s)| (k, external_sticky(s))).collect(),
            document_width: out.document_width,
            document_height: out.document_height,
        })
    }

    /// The page's words (`within`: only those below that element's key, with
    /// others; see `Renderer::subtree_words`).
    fn text_words_inner(&self, within: Option<u64>) -> Option<Vec<(u64, ExternalWord)>> {
        let t = pyro_render::profiling::on().then(Instant::now);
        let words = RENDERER.with(|r| {
            let r = r.try_borrow().ok()?;
            let r = r.as_ref()?;
            match within {
                Some(key) => r.subtree_words(self.page, key),
                None => r.page_words(self.page),
            }
        })?;
        if let Some(t) = t {
            READ_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        Some(
            words
                .into_iter()
                .map(|(k, w)| {
                    (
                        k,
                        ExternalWord {
                            x: w.x,
                            y: w.y,
                            width: w.width,
                            height: w.height,
                            fixed: w.fixed,
                            vertical_edges: w.vertical_edges,
                            edges: w.edges,
                        },
                    )
                })
                .collect(),
        )
    }
}

#[inline]
fn external_sticky(s: pyro_render::StickyBox) -> ExternalSticky {
    ExternalSticky { insets: s.insets, limit: s.limit, cb: s.cb }
}

impl GeometrySource for BlitzGeometry {
    fn active(&self) -> bool {
        !IN_TEMPLATE.load(Ordering::Relaxed) || pyro_render::fork_safe_fonts()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn set_base_url(&self, url: &str) {
        *self.base_url.borrow_mut() = BaseUrl::new(url);
    }

    fn set_subresource_loader(&self, loader: Arc<dyn SubresourceLoader>) {
        *self.fetcher.borrow_mut() = (self.fetchers)(Some(&loader));
        *self.loader.borrow_mut() = Some(loader);
        // What was laid out so far loaded through the fetcher before: the
        // next query builds the document again (no count of arrivals
        // reaches this one).
        self.resources.set(u64::MAX);
        self.last_image_owners_stamp.set(None);
    }

    fn stale(&self) -> bool {
        self.resources.get() != self.arrivals() || self.scroll_stale.get()
    }

    fn layout_stale(&self) -> bool {
        self.stale()
            || self.scroll_layout_stale.get()
            || (!IN_PDF_SYNC.with(|f| f.get())
                && RENDERER.with(|r| {
                    r.try_borrow()
                        .ok()
                        .and_then(|r| r.as_ref().map(|r| r.has_pending_screen_restore(self.page)))
                        .unwrap_or(false)
                }))
    }

    fn screen_layout_stale(&self) -> bool {
        self.stale() || self.scroll_layout_stale.get()
    }

    fn geometry_generation(&self) -> u64 {
        RENDERER.with(|r| {
            r.try_borrow()
                .ok()
                .and_then(|r| r.as_ref().map(|r| r.geometry_generation(self.page)))
                .unwrap_or(0)
        })
    }

    fn fonts_pending(&self) -> bool {
        let loader = self.loader.borrow();
        let Some(loader) = loader.as_ref() else { return false };
        let bodies = loader.bodies();
        // pyro: only the fonts this document asked for, by their keys (its own).
        if let Some(asked) = loader.asked_fonts() {
            return asked.iter().any(|key| bodies.pending(key));
        }
        bodies.any_pending(&loader.document(), |key| {
            let path = key.url().split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
            [".woff2", ".woff", ".ttf", ".otf"].iter().any(|e| path.ends_with(e))
        })
    }

    fn images_pending(&self) -> bool {
        let loader = self.loader.borrow();
        let Some(loader) = loader.as_ref() else { return false };
        let Some(asked) = loader.asked_images() else { return false };
        let bodies = loader.bodies();
        // Fast O(M) zero-alloc early exit when no asked image is pending.
        let mut pending_iter = asked.iter().filter(|key| bodies.pending(key));
        let Some(first_pending) = pending_iter.next() else {
            return false;
        };
        // pyro: only image requests the document still references (as laid out last), by request
        // (URL and options), not URL: one whose only rule or element went away is not waited for,
        // though another variant of its URL remains.
        // pyro: not an `<img>`'s own request: the document's image loader tracks those (an eager
        // image delays `load` there, a lazy one never does, whatever the renderer's request).
        let Some(referenced) = RENDERER.with(|r| {
            r.try_borrow().ok().and_then(|r| r.as_ref().and_then(|r| r.referenced_non_element_images(self.page)))
        }) else {
            return true;
        };
        let Some(second_pending) = pending_iter.next() else {
            // Single pending image (common case): O(I) URL filter before constructing LayoutBodyKey.
            let url_want = first_pending.url();
            let doc_want = first_pending.document();
            return referenced.iter().any(|(url, options)| {
                url == url_want
                    && bodies.effective_key(pyro_dom::layout::LayoutBodyKey::new(
                        doc_want,
                        url,
                        &request_options(options),
                        pyro_dom::layout::SubresourceKind::Image,
                    )) == *first_pending
            });
        };
        // Multiple pending images: O(M + I) URL pre-filter + hash set lookup.
        let mut pending_urls = rustc_hash::FxHashSet::default();
        let mut pending_keys = rustc_hash::FxHashSet::default();
        pending_urls.insert(first_pending.url());
        pending_keys.insert(first_pending);
        pending_urls.insert(second_pending.url());
        pending_keys.insert(second_pending);
        for key in pending_iter {
            pending_urls.insert(key.url());
            pending_keys.insert(key);
        }
        let doc_want = first_pending.document();
        referenced.iter().any(|(url, options)| {
            pending_urls.contains(url.as_str())
                && pending_keys.contains(&bodies.effective_key(pyro_dom::layout::LayoutBodyKey::new(
                    doc_want,
                    url,
                    &request_options(options),
                    pyro_dom::layout::SubresourceKind::Image,
                )))
        })
    }

    /// pyro: by the request key of this document's font request (its URL, `cross-origin()` and
    /// `integrity()`: two faces naming one URL with other modifiers are other requests), and
    /// whether its layout asked for it.
    fn font_load(&self, url: &str, crossorigin: Option<&str>, integrity: Option<&str>) -> Option<pyro_dom::geometry::FontLoad> {
        let loader = self.loader.borrow();
        let loader = loader.as_ref()?;
        let key = font_request_key(&loader.document(), url, crossorigin, integrity);
        Some(loader.bodies().font_load(&key, loader.asked_fonts().as_deref()))
    }

    /// pyro: by the same request key as [`Self::font_load`].
    fn font_bytes(&self, url: &str, crossorigin: Option<&str>, integrity: Option<&str>) -> Option<Arc<Vec<u8>>> {
        let loader = self.loader.borrow();
        let loader = loader.as_ref()?;
        let key = font_request_key(&loader.document(), url, crossorigin, integrity);
        let body = loader.bodies().get(&key)?;
        (!body.opaque).then(|| body.bytes.clone())
    }

    fn sync(&self, dom: &Dom, layout: &Layout) {
        if pyro_dom::layout::style_layout_timing() {
            pyro_render::blitz_set_style_layout_timing(true);
        }
        let t = profile::on().then(Instant::now);
        self.sync_inner(dom, layout.style(), false);
        if let Some(t) = t {
            profile::add(0, t.elapsed());
        }
    }

    fn set_scroll(&self, elements: Vec<(u64, (f64, f64))>, viewport: (f64, f64)) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                let r = r.get_or_insert_with(new_layout_renderer);
                if r.set_timeline_scroll(self.page, elements, viewport) || r.uses_scroll_markers(self.page) {
                    self.scroll_stale.set(true);
                }
            }
        });
    }

    fn set_pointer(&self, point: Option<(f64, f64)>) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                let Some(r) = r.as_mut() else { return };
                if r.set_pointer(self.page, point) {
                    self.scroll_stale.set(true);
                }
            }
        });
    }

    fn set_scroll_directions(&self, directions: Vec<(u64, (i8, i8))>) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                let r = r.get_or_insert_with(new_layout_renderer);
                if r.set_scroll_directions(self.page, directions) {
                    self.scroll_stale.set(true);
                }
            }
        });
    }

    fn set_snapped(&self, snapped: Vec<(u64, (bool, bool))>) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                let r = r.get_or_insert_with(new_layout_renderer);
                if r.set_snapped(self.page, snapped) {
                    self.scroll_stale.set(true);
                }
            }
        });
    }

    fn set_scroll_targets(&self, targets: Vec<(u64, u64)>) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                let r = r.get_or_insert_with(new_layout_renderer);
                if r.set_scroll_targets(self.page, targets) {
                    self.scroll_stale.set(true);
                }
            }
        });
    }

    fn set_stuck(&self, stuck: Vec<(u64, u8)>) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                let r = r.get_or_insert_with(new_layout_renderer);
                if r.set_stuck(self.page, stuck) {
                    self.scroll_stale.set(true);
                }
            }
        });
    }

    fn uses_scroll_state(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.uses_scroll_state(self.page))))
    }

    fn sync_styles(&self, dom: &Dom, style: &StyleEngine) {
        if pyro_dom::layout::style_layout_timing() {
            pyro_render::blitz_set_style_layout_timing(true);
        }
        let t = profile::on().then(Instant::now);
        self.sync_inner(dom, style, true);
        if let Some(t) = t {
            profile::add(0, t.elapsed());
        }
    }

    fn style_and_layout_nanos(&self) -> (u64, u64) {
        pyro_render::blitz_style_and_layout_nanos()
    }

    fn resolved_style_value(&self, key: u64, property: &str) -> Option<String> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.resolved_style_value(self.page, key, property))
    }

    fn anchor_scroll_shift(&self, key: u64, scroll: &dyn Fn(Option<u64>) -> (f64, f64), sticky: &dyn Fn(u64) -> (f64, f64)) -> (f64, f64) {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.anchor_scroll_shift(self.page, key, scroll, sticky)).unwrap_or_default()
    }

    fn resolved_transform_value(&self, key: u64, property: &str, style: &style::properties::ComputedValues) -> Option<String> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.resolved_transform_value(self.page, key, property, style))
    }

    fn authored_editing_style(&self, key: u64, properties: &[&str], white_space: &str) -> Vec<(&'static str, String)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.authored_editing_style(self.page, key, properties, white_space)).unwrap_or_default()
    }

    fn svg_geometry_properties(&self, key: u64) -> Vec<(&'static str, String)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.svg_geometry_properties(self.page, key)).unwrap_or_default()
    }

    fn sampled_calc_size(&self, key: u64, width: bool, style: &style::properties::ComputedValues) -> Option<f32> {
        RENDERER.with(|renderer| renderer.try_borrow().ok()?.as_ref()?.sampled_calc_size(self.page, key, width, style))
    }

    fn viewport_scrolls_leftward(&self) -> Option<bool> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.viewport_scrolls_leftward(self.page))
    }

    fn content_visibility_state(&self) -> Vec<(u64, bool, [Option<f32>; 2])> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| Some(r.as_ref()?.content_visibility_state(self.page)))).unwrap_or_default()
    }

    fn content_visibility_auto_states(&self) -> Vec<(u64, bool)> {
        RENDERER
            .with(|r| r.try_borrow().ok().and_then(|r| Some(r.as_ref()?.content_visibility_auto_states(self.page))))
            .unwrap_or_default()
    }

    fn has_content_visibility_auto(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.has_content_visibility_auto(self.page))))
    }

    fn has_anchor_sources(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.has_anchor_sources(self.page))))
    }

    fn content_visibility_skipped(&self, key: u64, ancestors: bool) -> bool {
        RENDERER.with(|r| {
            r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.content_visibility_skipped(self.page, key, ancestors)))
        })
    }

    fn content_visibility_frame(&self) {
        let changed = RENDERER.with(|r| {
            r.try_borrow_mut().ok().and_then(|mut r| Some(r.as_mut()?.content_visibility_frame(self.page))).unwrap_or(false)
        });
        if changed {
            self.scroll_stale.set(true);
        }
    }

    fn has_remembered_size_candidates(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.has_remembered_size_candidates(self.page))))
    }

    fn record_remembered_sizes(&self, synced: bool) {
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                if let Some(r) = r.as_mut() {
                    r.record_remembered_sizes(self.page, synced);
                }
            }
        });
    }

    fn force_content_visibility(&self, key: u64) -> bool {
        let forced = RENDERER.with(|r| {
            r.try_borrow_mut().ok().and_then(|mut r| Some(r.as_mut()?.force_content_visibility(self.page, key))).unwrap_or(false)
        });
        if forced {
            self.mirror_dirty.set(true);
        }
        forced
    }

    fn force_hidden_contents(&self, key: u64) -> bool {
        let forced = RENDERER.with(|r| {
            r.try_borrow_mut().ok().and_then(|mut r| Some(r.as_mut()?.force_hidden_contents(self.page, key))).unwrap_or(false)
        });
        if forced {
            self.mirror_dirty.set(true);
        }
        forced
    }

    fn force_own_hidden_contents(&self, key: u64) -> bool {
        let forced = RENDERER.with(|r| {
            r.try_borrow_mut().ok().and_then(|mut r| Some(r.as_mut()?.force_hidden_contents_at(self.page, key, true))).unwrap_or(false)
        });
        if forced {
            self.mirror_dirty.set(true);
        }
        forced
    }

    fn element_box(&self, key: u64) -> Option<ExternalBox> {
        let t = profile::on().then(Instant::now);
        let b = self.element_box_inner(key);
        if let Some(t) = t {
            profile::add(3, t.elapsed());
        }
        b
    }

    fn element_quads(&self, key: u64) -> Option<pyro_dom::layout::ExternalQuads> {
        let q = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_quads(self.page, key))?;
        Some(external_quads(q))
    }

    fn container_matches(&self, key: u64, condition: &str) -> Option<bool> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.container_matches(self.page, key, condition))
    }

    fn transition_pseudo_quads(&self, key: u64, pseudo: &style::selector_parser::PseudoElement) -> Option<pyro_dom::layout::ExternalQuads> {
        let q = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.transition_pseudo_quads(self.page, key, pseudo))?;
        Some(external_quads(q))
    }

    fn hit_plane(&self, key: u64, x: f64, y: f64) -> Option<pyro_dom::geometry::HitPlane> {
        let (inside, depth) = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.hit_plane(self.page, key, x, y))?;
        Some(pyro_dom::geometry::HitPlane { inside, depth })
    }

    fn hit_shape(&self, key: u64, kind: pyro_dom::geometry::HitShapeKind, x: f64, y: f64) -> bool {
        use pyro_dom::geometry::HitShapeKind;
        let shape = match kind {
            HitShapeKind::ClipPath => pyro_render::HitShape::ClipPath,
            HitShapeKind::Own => pyro_render::HitShape::Own,
            HitShapeKind::Overflow => pyro_render::HitShape::Overflow,
        };
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.hit_shape(self.page, key, shape, x, y)))).unwrap_or(true)
    }

    fn element_fragments(&self, key: u64) -> Option<Vec<[f64; 4]>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_fragments(self.page, key))
    }

    fn overflowing_text_hits(&self, key: u64, border: [f64; 4]) -> Vec<[f64; 4]> {
        RENDERER.with(|renderer| renderer.try_borrow().ok()?.as_ref().map(|r| r.overflowing_text_hits(self.page, key, border))).unwrap_or_default()
    }

    fn has_fragmented_boxes(&self) -> bool {
        RENDERER.with(|r| {
            r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.has_fragmented_boxes(self.page)))
        })
    }

    fn element_image(&self, key: u64, scale: f64) -> Option<pyro_dom::geometry::ElementImage> {
        self.element_image_with_backdrop(key, scale, None)
    }

    fn element_image_with_backdrop(
        &self,
        key: u64,
        scale: f64,
        backdrop: Option<(u32, u32, &[u8], f64, f64)>,
    ) -> Option<pyro_dom::geometry::ElementImage> {
        let (image, taints, (width, height), (offset_x, offset_y), scene) = RENDERER.with(|r| {
            r.try_borrow_mut()
                .ok()?
                .as_mut()?
                .paint_element_with_backdrop(self.page, key, scale, backdrop)
        })?;
        Some(pyro_dom::geometry::ElementImage {
            width,
            height,
            offset_x,
            offset_y,
            pixel_width: image.width,
            pixel_height: image.height,
            rgba: image.data,
            taints,
            scene,
        })
    }

    fn set_canvases(&self, canvases: &[(u64, u32, u32, std::sync::Arc<Vec<u8>>)]) {
        self.mirror_dirty.set(true);
        let imgs: Vec<pyro_render::CanvasImage> = canvases
            .iter()
            .map(|(key, width, height, rgba)| pyro_render::CanvasImage {
                key: *key,
                width: *width,
                height: *height,
                rgba: rgba.clone(),
                tainting: false,
                premultiplied: false,
            })
            .collect();
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                if let Some(r) = r.as_mut() {
                    r.set_page_canvases(self.page, &imgs);
                }
            }
        });
    }

    fn set_image_time_ms(&self, ms: f64) {
        self.mirror_dirty.set(true);
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                if let Some(r) = r.as_mut() {
                    r.set_page_image_time_ms(self.page, ms);
                }
            }
        });
    }

    fn set_selection_and_highlights(
        &self,
        selection: Option<((u64, u32), (u64, u32))>,
        highlights: &[(Option<String>, Vec<((u64, u32), (u64, u32))>)],
    ) {
        self.mirror_dirty.set(true);
        RENDERER.with(|r| {
            if let Ok(mut r) = r.try_borrow_mut() {
                if let Some(r) = r.as_mut() {
                    r.set_page_selection_and_highlights(self.page, selection, highlights);
                }
            }
        });
    }

    fn geometry(&self) -> Option<ExternalGeometry> {
        let t = profile::on().then(Instant::now);
        let g = self.geometry_inner();
        if let Some(t) = t {
            profile::add(2, t.elapsed());
        }
        g
    }

    fn text_words(&self) -> Option<Vec<(u64, ExternalWord)>> {
        let t = profile::on().then(Instant::now);
        let w = self.text_words_inner(None);
        if let Some(t) = t {
            profile::add(2, t.elapsed());
        }
        w
    }

    fn subtree_words(&self, key: u64) -> Option<Vec<(u64, ExternalWord)>> {
        let t = profile::on().then(Instant::now);
        let w = self.text_words_inner(Some(key));
        if let Some(t) = t {
            profile::add(2, t.elapsed());
        }
        w
    }

    fn visit_geometry(
        &self,
        on_box: &mut dyn FnMut(u64, ExternalBox),
        on_sticky: &mut dyn FnMut(u64, ExternalSticky),
    ) -> Option<(f64, f64)> {
        let t = profile::on().then(Instant::now);
        let mut on_b = |k: u64, b: pyro_render::LayoutBox| on_box(k, external(b));
        let mut on_s = |k: u64, s: pyro_render::StickyBox| on_sticky(k, external_sticky(s));
        let (w, h, scene) = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.visit_page_layout(self.page, &mut on_b, &mut on_s))?;
        READ_NS.fetch_add(scene.as_nanos() as u64, Ordering::Relaxed);
        if let Some(t) = t {
            profile::add(2, t.elapsed());
        }
        Some((w, h))
    }

    fn visit_words(
        &self,
        within: Option<u64>,
        on_word: &mut dyn FnMut(u64, ExternalWord),
    ) -> Option<()> {
        let t_prof = profile::on().then(Instant::now);
        let t_read = pyro_render::profiling::on().then(Instant::now);
        let mut on_w = |k: u64, w: pyro_render::TextWord| {
            on_word(
                k,
                ExternalWord {
                    x: w.x,
                    y: w.y,
                    width: w.width,
                    height: w.height,
                    fixed: w.fixed,
                    vertical_edges: w.vertical_edges,
                    edges: w.edges,
                },
            );
        };
        let res = RENDERER.with(|r| {
            let r = r.try_borrow().ok()?;
            let r = r.as_ref()?;
            match within {
                Some(key) => r.visit_subtree_words(self.page, key, &mut on_w),
                None => r.visit_page_words(self.page, &mut on_w),
            }
        });
        if let Some(t) = t_read {
            READ_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        if let Some(t) = t_prof {
            profile::add(2, t.elapsed());
        }
        res
    }

    fn sticky_element(&self, key: u64) -> Option<ExternalSticky> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.sticky_element(self.page, key)).map(external_sticky)
    }

    fn sticky_elements(&self) -> Vec<(u64, ExternalSticky)> {
        RENDERER
            .with(|r| r.try_borrow().ok()?.as_ref()?.sticky_elements(self.page))
            .unwrap_or_default()
            .into_iter()
            .map(|(k, s)| (k, external_sticky(s)))
            .collect()
    }

    fn hit_candidates(
        &self,
        probe: &pyro_dom::layout::HitProbe,
        offset: &dyn Fn(u64) -> (f64, f64),
        shifted: &[u64],
    ) -> Option<Vec<pyro_dom::layout::HitVisit>> {
        let t = pyro_render::profiling::on().then(Instant::now);
        let probe = pyro_render::HitProbe {
            x: probe.x,
            y: probe.y,
            ignore_x: probe.ignore_x,
            window_scroll: probe.window_scroll,
        };
        // (The hit bounds are brought up to date under a borrow of their own:
        // `offset` reads scroll offsets through the renderer.)
        RENDERER.with(|r| {
            if let Some(r) = r.try_borrow_mut().ok().as_mut().and_then(|r| r.as_mut()) {
                r.ensure_hit_bounds(self.page);
            }
        });
        let visits =
            RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.hit_candidates(self.page, &probe, offset, shifted))?;
        if let Some(t) = t {
            READ_NS.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        Some(
            visits
                .into_iter()
                .map(|v| pyro_dom::layout::HitVisit {
                    key: v.key,
                    order: v.order,
                    bounds: external(v.bounds),
                    hit: v.hit,
                })
                .collect(),
        )
    }

    fn document_size(&self) -> Option<(f64, f64)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.document_size(self.page))
    }

    fn document_content_size(&self) -> Option<(f64, f64)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.document_content_size(self.page))
    }

    fn viewport_gutters(&self) -> Option<[f64; 4]> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.viewport_gutters(self.page))
    }

    fn viewport_scrollbar_sizes(&self) -> (f64, f64) {
        RENDERER
            .with(|r| Some(r.try_borrow().ok()?.as_ref()?.viewport_scrollbar_sizes(self.page)))
            .unwrap_or((0.0, 0.0))
    }

    fn element_style(&self, key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        if self.undisplayed_populated.get() {
            if let Some(style) = self.undisplayed.borrow().get(&key) {
                return Some(style.clone());
            }
        }
        let (style, resolved) = RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_style_resolved(self.page, key))?;
        if resolved {
            self.undisplayed_populated.set(true);
            self.undisplayed.borrow_mut().insert(key, style.clone());
        }
        Some(style)
    }

    fn element_unforced_style(&self, key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_unforced_style(self.page, key))
    }

    fn svg_filter_visited_differs(&self, key: u64) -> Option<bool> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.svg_filter_visited_differs(self.page, key))
    }

    fn generated_hit(&self, owner: u64, x: f64, y: f64) -> Option<pyro_dom::geometry::GeneratedHit> {
        RENDERER.with(|r| r.try_borrow_mut().ok()?.as_mut()?.generated_hit(self.page, owner, x, y))
    }

    fn flex_reading_positions(&self, owner: u64) -> Vec<(u64, usize, usize)> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.flex_reading_positions(self.page, owner))).unwrap_or_default())
    }

    fn grid_item_starts(&self, owner: u64) -> Vec<(u64, u16, u16)> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.grid_item_starts(self.page, owner))).unwrap_or_default())
    }

    fn grid_lanes_items(&self, owner: u64) -> Vec<pyro_dom::geometry::GridLanesItem> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.grid_lanes_items(self.page, owner))).unwrap_or_default())
    }

    fn fieldset_legend_extra(&self, owner: u64) -> f64 {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.fieldset_legend_extra(self.page, owner))).unwrap_or(0.0))
    }

    fn css_animation_frames(&self, key: u64, name: &str) -> Option<Vec<pyro_dom::animation::CssKeyframeStep>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.css_animation_frames(self.page, key, name))
    }

    fn transition_animation_frames(&self, root: u64, pseudo: &str, name: &str) -> Option<Vec<pyro_dom::animation::CssKeyframeStep>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.transition_animation_frames(self.page, root, pseudo, name))
    }

    fn sampled_font_style(
        &self, key: u64, pseudo: Option<&style::selector_parser::PseudoElement>,
        size: Option<&style::properties::ComputedValues>, line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<pyro_dom::timing::StyleSnapshot> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.sampled_font_style(self.page, key, pseudo, size, line_height, root_size))
    }

    fn sampled_transition_style(
        &self,
        key: u64,
        pseudo: Option<&style::selector_parser::PseudoElement>,
        custom_chain: &[(u64, Option<style::selector_parser::PseudoElement>, Vec<(String, String, bool)>)],
        size: Option<&style::properties::ComputedValues>,
        line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<pyro_dom::timing::StyleSnapshot> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.sampled_transition_style(self.page, key, pseudo, custom_chain, size, line_height, root_size))
    }

    fn cascade_transition_effects(
        &self,
        key: u64,
        pseudo: Option<&style::selector_parser::PseudoElement>,
        base: &style::properties::ComputedValues,
        effects: &[pyro_dom::animation::Effect],
    ) -> Option<pyro_dom::timing::StyleSnapshot> {
        let converted: Vec<_> = effects.iter().map(animation_effect).collect();
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.cascade_transition_effects(self.page, key, pseudo, base, &converted))
    }

    fn element_timing_style(
        &self, key: u64, pseudo: Option<&style::selector_parser::PseudoElement>,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_timing_style(self.page, key, pseudo))
    }

    fn element_starting_style(&self, key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_starting_style(self.page, key))
    }

    fn element_pseudo_starting_style(&self, key: u64, pseudo: u8) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_pseudo_starting_style(self.page, key, pseudo))
    }

    fn view_transition_names_valid(&self, root: u64) -> bool {
        RENDERER.with(|renderer| renderer.try_borrow().ok().and_then(|renderer| renderer.as_ref().map(|renderer| renderer.view_transition_names(self.page, root).0)).unwrap_or(false))
    }

    fn view_transition_rule(&self) -> Option<(bool, Vec<String>)> {
        RENDERER.with(|renderer| renderer.try_borrow().ok()?.as_ref()?.view_transition_rule(self.page))
    }

    fn layout_containment_eligible(&self, key: u64) -> bool {
        RENDERER.with(|renderer| renderer.try_borrow().ok().and_then(|renderer| renderer.as_ref()?.layout_containment_eligible(self.page, key))).unwrap_or(false)
    }

    fn set_transition_boxes(&self, root: u64, old: &[pyro_dom::geometry::TransitionBox], new: &[pyro_dom::geometry::TransitionBox]) -> bool {
        if old.len() > 256 || new.len() > 256 { return false; }
        let convert = |boxes: &[pyro_dom::geometry::TransitionBox]| boxes.iter().map(|item| pyro_render::TransitionBox { key: item.key, name: item.name.clone(), size: item.size, transform: item.transform, transform_3d: item.transform_3d, ink: item.ink, image: None, group_styles: item.group_styles.clone(), group_classes: item.group_classes.clone(), containing_group: item.containing_group.clone(), children_border: item.children_border.clone(), children_border_insets: item.children_border_insets }).collect::<Vec<_>>();
        let ok = RENDERER.with(|renderer| renderer.try_borrow_mut().ok()?.as_mut()?.set_transition_boxes(self.page, root, &convert(old), &convert(new))).is_some();
        if ok { self.mirror_dirty.set(true); }
        ok
    }

    fn update_transition_new_boxes(&self, root: u64, old: &[pyro_dom::geometry::TransitionBox], new: &[pyro_dom::geometry::TransitionBox]) -> bool {
        if old.len() > 256 || new.len() > 256 { return false; }
        let convert = |boxes: &[pyro_dom::geometry::TransitionBox]| boxes.iter().map(|item| pyro_render::TransitionBox { key: item.key, name: item.name.clone(), size: item.size, transform: item.transform, transform_3d: item.transform_3d, ink: item.ink, image: None, group_styles: item.group_styles.clone(), group_classes: item.group_classes.clone(), containing_group: item.containing_group.clone(), children_border: item.children_border.clone(), children_border_insets: item.children_border_insets }).collect::<Vec<_>>();
        let ok = RENDERER.with(|renderer| renderer.try_borrow_mut().ok().and_then(|mut r| Some(r.as_mut()?.update_transition_new_boxes(self.page, root, &convert(old), &convert(new))))).unwrap_or(false);
        if ok { self.mirror_dirty.set(true); }
        ok
    }

    fn set_transition_samples(&self, root:u64, values:&[(usize,usize,f64)]) -> bool {
        let ok = RENDERER.with(|renderer| Some(renderer.try_borrow_mut().ok()?.as_mut()?.set_transition_samples(self.page,root,values))).unwrap_or(false);
        if ok { self.mirror_dirty.set(true); }
        ok
    }

    fn set_transition_scripted(&self, root: u64, values: &[(String, String)]) -> bool {
        let ok = RENDERER.with(|renderer| Some(renderer.try_borrow_mut().ok()?.as_mut()?.set_transition_scripted(self.page, root, values))).unwrap_or(false);
        if ok { self.mirror_dirty.set(true); }
        ok
    }

    fn transition_animation_styles(&self, root: u64) -> Option<Vec<(usize,String, style::servo_arc::Arc<style::properties::ComputedValues>)>> {
        RENDERER.with(|renderer| renderer.try_borrow().ok()?.as_ref()?.transition_animation_styles(self.page, root))
    }

    fn clear_transition_boxes(&self, root: u64) {
        self.mirror_dirty.set(true);
        RENDERER.with(|renderer| { if let Ok(mut renderer) = renderer.try_borrow_mut() { if let Some(renderer) = renderer.as_mut() { renderer.clear_transition_boxes(self.page, root); } } });
    }

    fn capture_transition(&self, root: u64, old: bool, pixels: u64, work: &mut u64) -> Option<Vec<pyro_dom::geometry::TransitionBox>> {
        self.capture_transition_with_frames(root, old, pixels, work, &[])
    }

    fn capture_transition_with_frames(
        &self,
        root: u64,
        old: bool,
        pixels: u64,
        work: &mut u64,
        child_transitions: &[pyro_dom::geometry::TransitionFrame],
    ) -> Option<Vec<pyro_dom::geometry::TransitionBox>> {
        RENDERER.with(|renderer| Some(renderer.try_borrow_mut().ok()?.as_mut()?.capture_transition_budgeted_with_frames(self.page, root, old, pixels, work, &mut 0, child_transitions)?.into_iter().map(|item| {
            let (rgba, raster_size) = match item.image {
                Some(image) => (Some(Arc::new(image.data)), (image.width, image.height)),
                None => (None, (0, 0)),
            };
            pyro_dom::geometry::TransitionBox {
                key: item.key, name: item.name, size: item.size, transform: item.transform, transform_3d: item.transform_3d, ink: item.ink, rgba, raster_size, group_styles: item.group_styles, group_classes: item.group_classes, containing_group: item.containing_group, children_border: item.children_border, children_border_insets: item.children_border_insets,
            }
        }).collect()))
    }

    fn capture_paused_transition_scope(
        &self,
        scope: u64,
        pixels: u64,
        work: &mut u64,
    ) -> Option<Option<pyro_dom::geometry::TransitionBox>> {
        RENDERER.with(|renderer| {
            let item = renderer.try_borrow_mut().ok()?.as_mut()?.capture_paused_scope(self.page, scope, pixels, work, &mut 0)?;
            Some(item.map(|item| {
                let (rgba, raster_size) = match item.image {
                    Some(image) => (Some(Arc::new(image.data)), (image.width, image.height)),
                    None => (None, (0, 0)),
                };
                pyro_dom::geometry::TransitionBox {
                    key: item.key, name: item.name, size: item.size, transform: item.transform, transform_3d: item.transform_3d, ink: item.ink, rgba, raster_size, group_styles: item.group_styles, group_classes: item.group_classes, containing_group: item.containing_group, children_border: item.children_border, children_border_insets: item.children_border_insets,
                }
            }))
        })
    }

    fn element_displayed(&self, key: u64) -> Option<bool> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_displayed(self.page, key))
    }

    fn column_boxes(&self, key: u64) -> Vec<[f64; 4]> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.column_boxes(self.page, key))).unwrap_or_default())
    }

    fn scroll_marker_at(&self, x: f64, y: f64) -> Option<(u64, Option<u32>)> {
        RENDERER.with(|r| r.try_borrow_mut().ok()?.as_mut()?.scroll_marker_at(self.page, x, y))
    }

    fn scroll_marker_group_at(&self, x: f64, y: f64) -> Option<u64> {
        RENDERER.with(|r| r.try_borrow_mut().ok()?.as_mut()?.scroll_marker_group_at(self.page, x, y))
    }

    fn scroll_marker_group_targets(&self, owner: u64) -> Option<(Vec<Option<(u64, Option<u32>)>>, Option<usize>)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.scroll_marker_group_targets(self.page, owner))
    }

    fn scroll_marker_snap_areas(&self, owner: u64) -> Vec<(u64, [f64; 4], bool, String, bool)> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.scroll_marker_snap_areas(self.page, owner))).unwrap_or_default())
    }

    fn scroll_button_hit(&self, owner: u64, x: f64, y: f64) -> Option<((i8, i8), bool)> {
        RENDERER.with(|r| r.try_borrow_mut().ok()?.as_mut()?.scroll_button_hit(self.page, owner, x, y))
    }

    fn scroll_button_owner_at(&self, x: f64, y: f64) -> Option<u64> {
        RENDERER.with(|r| r.try_borrow_mut().ok()?.as_mut()?.scroll_button_owner_at(self.page, x, y))
    }

    fn list_marker_owner_at(&self, x: f64, y: f64) -> Option<u64> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.list_marker_owner_at(self.page, x, y))
    }

    fn interest_button_owner_at(&self, x: f64, y: f64) -> Option<u64> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.interest_button_owner_at(self.page, x, y))
    }

    fn uses_scroll_snap(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.uses_scroll_snap(self.page))))
    }

    fn uses_scroll_initial_target(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().is_some_and(|r| r.as_ref().is_some_and(|r| r.uses_scroll_initial_target(self.page))))
    }

    fn mandatory_snap_containers(&self) -> Vec<u64> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.mandatory_snap_containers(self.page))).unwrap_or_default())
    }

    fn initial_scroll_targets(&self) -> Vec<u64> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| r.as_ref().map(|r| r.initial_scroll_targets(self.page))).unwrap_or_default())
    }

    fn take_scroll_group_moves(&self) -> Vec<u64> {
        RENDERER.with(|r| {
            r.try_borrow_mut()
                .ok()
                .as_deref_mut()
                .and_then(Option::as_mut)
                .map(|r| r.take_scroll_group_moves(self.page))
                .unwrap_or_default()
        })
    }

    fn anchor_used(&self, key: u64) -> Option<[Option<f32>; 10]> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.anchor_used(self.page, key))
    }

    fn rendered_try_style(&self, key: u64) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.rendered_try_style(self.page, key))
    }

    fn position_try_keys(&self) -> Vec<u64> {
        RENDERER.with(|r| {
            r.try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.position_try_keys(self.page)))
                .unwrap_or_default()
        })
    }

    fn take_anchor_evals(&self) -> Vec<(u64, [Option<f32>; 10], [Option<f32>; 10])> {
        RENDERER.with(|r| {
            r.try_borrow_mut()
                .ok()
                .as_deref_mut()
                .and_then(Option::as_mut)
                .map(|r| r.take_anchor_evals(self.page))
                .unwrap_or_default()
        })
    }

    fn take_style_changes(
        &self,
    ) -> Vec<(u64, u8, style::servo_arc::Arc<style::properties::ComputedValues>, style::servo_arc::Arc<style::properties::ComputedValues>)>
    {
        RENDERER.with(|r| {
            r.try_borrow_mut()
                .ok()
                .as_deref_mut()
                .and_then(Option::as_mut)
                .map(|r| r.take_style_changes(self.page))
                .unwrap_or_default()
        })
    }

    fn timeline_state(
        &self,
        source: Option<u64>,
        subject: Option<u64>,
        pseudo: u8,
        axis: u8,
        inset: [(u8, f64); 2],
    ) -> Option<(f64, f64, f64, Option<u64>, (f64, f64), f64, f64)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.timeline_state(self.page, source, subject, pseudo, axis, inset))
    }

    fn named_timeline(
        &self,
        target: u64,
        pseudo: u8,
        name: &str,
    ) -> Option<(u64, u8, bool, String, String)> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.named_timeline(self.page, target, pseudo, name))
    }

    fn element_pseudo_style(
        &self,
        key: u64,
        pseudo: &style::selector_parser::PseudoElement,
        generated_only: bool,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.element_pseudo_style(self.page, key, pseudo, generated_only))
    }

    fn first_line_text_len(&self, key: u64) -> Option<usize> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.first_line_text_len(self.page, key))
    }

    fn generated_alt_text(&self, key: u64, before: bool) -> Option<String> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.generated_alt_text(self.page, key, before))
    }

    fn generated_marker_text(&self, key: u64) -> Option<String> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.generated_marker_text(self.page, key))
    }

    fn transition_pseudo_owner_at(&self, x: f64, y: f64) -> Option<u64> {
        RENDERER.with(|r| r.try_borrow_mut().ok()?.as_mut()?.transition_pseudo_owner_at(self.page, x, y))
    }

    fn page_id(&self) -> Option<u64> {
        Some(self.page)
    }

    fn layout_worklet_keys(&self) -> Vec<u64> {
        collect_layout_worklets(self.page).into_iter().map(|(k, _)| k).collect()
    }

    fn paint_worklet_requests(
        &self,
        _dom: &Dom,
        input_properties: &rustc_hash::FxHashMap<String, Vec<String>>,
    ) -> Vec<pyro_dom::geometry::PaintWorkletRequest> {
        RENDERER.with(|r| {
            r.try_borrow()
                .ok()
                .and_then(|r| Some(r.as_ref()?.collect_paint_worklets(self.page, input_properties)))
                .unwrap_or_default()
        })
    }

    fn transition_hidden_elements(&self) -> Vec<u64> {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| Some(r.as_ref()?.transition_hidden_elements(self.page))).unwrap_or_default())
    }

    fn transition_pseudo_used_size(
        &self,
        key: u64,
        pseudo: &style::selector_parser::PseudoElement,
        property: &str,
    ) -> Option<String> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.transition_pseudo_used_size(self.page, key, pseudo, property))
    }

    fn marker_used_size(&self, key: u64, property: &str) -> Option<String> {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.marker_used_size(self.page, key, property))
    }

    fn may_have_generated_before_after(&self) -> bool {
        RENDERER.with(|r| {
            r.try_borrow()
                .ok()
                .and_then(|r| Some(r.as_ref()?.may_have_generated_before_after(self.page)))
                .unwrap_or(true)
        })
    }

    fn hit_generation(&self) -> u64 {
        RENDERER.with(|r| {
            r.try_borrow()
                .ok()
                .and_then(|r| Some(r.as_ref()?.hit_generation(self.page)))
                .unwrap_or(0)
        })
    }

    fn element_has_generated_before_after(&self, key: u64) -> bool {
        RENDERER.with(|r| {
            r.try_borrow()
                .ok()
                .and_then(|r| Some(r.as_ref()?.element_has_generated_before_after(self.page, key)))
                .unwrap_or(true)
        })
    }

    fn has_sticky(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok().and_then(|r| Some(r.as_ref()?.has_sticky(self.page))).unwrap_or(false))
    }

    fn styles_depend_on_active(&self) -> bool {
        RENDERER.with(|r| r.try_borrow().ok()?.as_ref()?.styles_depend_on_active(self.page)).unwrap_or(true)
    }
}

/// `Page.printToPDF` from the page document's own Blitz document (the one
/// its layout queries were answered from), on this thread. `None`: the
/// document has no Blitz geometry.
pub fn print_pdf(
    dom: &Dom,
    layout: &Layout,
    opts: &pyro_render::PdfOptions,
) -> Option<Result<pyro_render::PdfOutput, String>> {
    let paint = match paint_pdf(dom, layout, opts)? {
        Ok(paint) => paint,
        Err(e) => return Some(Err(e)),
    };
    RENDERER.with(|r| {
        let mut r = r.try_borrow_mut().ok()?;
        Some(r.as_mut()?.write_pdf(paint).map_err(|e| e.to_string()))
    })
}

/// Forgets that the render thread's framebuffer holds `layout`'s page as last painted by
/// [`paint_viewport_capture`] (it dropped it, or another job replaced it): the next paint of
/// the viewport is a whole one.
pub fn forget_live_viewport(layout: &Layout) {
    let Some(source) = layout.geometry_source() else { return };
    let Some(blitz) = source.as_any().downcast_ref::<BlitzGeometry>() else { return };
    RENDERER.with(|r| {
        if let Ok(mut r) = r.try_borrow_mut() {
            if let Some(r) = r.as_mut() {
                r.clear_live_fb_meta(blitz.page);
            }
        }
    });
}

/// Paints `dom`'s `Area::Viewport` capture directly on the browser thread's single Blitz
/// document: tries the zero-copy dirty-rect `DirtyTile` path first (handling both unchanged
/// frames and small in-place text/class edits without a full paint or full raster), falling
/// back to a full `paint_live_page` that refreshes `RenderWorker`'s `live_fb` cache.
pub fn paint_viewport_capture(
    dom: &Dom,
    layout: &Layout,
    background: Option<[u8; 4]>,
    visited_urls: &[String],
    image_time_ms: f64,
) -> Option<Result<pyro_render::LiveCapturePaint, String>> {
    let v = layout.viewport();
    let (scroll_x, scroll_y) = (layout.scroll_x() as f64, layout.scroll_y() as f64);
    let opts = pyro_render::LivePaintOptions {
        width: v.width,
        height: v.height,
        dpr: v.device_scale_factor,
        scroll_x,
        scroll_y,
        background,
        clip: None,
        image_time_ms,
    };
    let style = layout.style();
    let (dom_version, sheet_generation, _, _) = style.observation_stamp(dom);
    let invalidations = style.invalidations();
    let viewport_key = (
        v.width,
        v.height,
        v.device_scale_factor.to_bits(),
        v.color_scheme == pyro_dom::media::ColorScheme::Dark,
        v.print,
        pyro_render::InputCapabilities {
            pointer: match v.pointer {
                pyro_dom::media::Pointer::None => pyro_render::Pointer::None,
                pyro_dom::media::Pointer::Fine => pyro_render::Pointer::Fine,
                pyro_dom::media::Pointer::Coarse => pyro_render::Pointer::Coarse,
            },
            hover: v.hover,
        },
        pyro_render::media_environment(v),
        v.classic_scrollbars.unwrap_or_else(pyro_render::default_classic_scrollbars),
    );

    // Fast path: check if the browser thread's Mirror is already at the exact state cached
    // on RenderWorker, and either unchanged or updated by a small FastDomChange batch.
    if let Some(source) = layout.geometry_source() {
        if let Some(blitz) = source.as_any().downcast_ref::<BlitzGeometry>() {
            if let Some((prev_version, prev_gen, prev_vp, prev_inv)) = blitz.synced.get() {
                if prev_gen == sheet_generation
                    && prev_vp == viewport_key
                    && prev_inv == invalidations
                    && !blitz.layout_stale()
                    && blitz.snapshot_adopted_version.get() == style.adopted_version()
                {
                    let meta_dom_version = RENDERER.with(|r| {
                        r.try_borrow().ok().and_then(|r| r.as_ref().and_then(|r| r.live_fb_dom_version(blitz.page)))
                    });
                    let effective_prev = blitz.deferred_inert_version.get().unwrap_or(prev_version);
                    let (fast_changes, already_style_synced) = if prev_version == dom_version {
                        if let Some(mv) = meta_dom_version.filter(|&mv| mv != dom_version) {
                            (dom.fast_dom_changes(style.document(), mv), true)
                        } else {
                            (None, false)
                        }
                    } else {
                        (dom.fast_dom_changes(style.document(), effective_prev), false)
                    };
                    if (prev_version == dom_version && !already_style_synced) || fast_changes.is_some() {
                        let tile = RENDERER.with(|r| {
                            let mut r = r.try_borrow_mut().ok()?;
                            let r = r.as_mut()?;
                            r.set_page_visited_urls(blitz.page, visited_urls);
                            r.try_paint_live_viewport_dirty(
                                blitz.page,
                                &opts,
                                dom_version,
                                sheet_generation,
                                fast_changes.as_deref(),
                                already_style_synced,
                            )
                        });
                        if let Some(res) = tile {
                            return match res {
                                Ok(paint) => {
                                    if prev_version != dom_version {
                                        blitz.synced.set(Some((dom_version, sheet_generation, viewport_key, invalidations)));
                                        blitz.deferred_inert_version.set(None);
                                        blitz.last_style_only.set(false);
                                        blitz.had_incremental_sync.set(true);
                                        layout.mark_external_synced(dom);
                                    }
                                    Some(Ok(paint))
                                }
                                Err(e) => Some(Err(e.to_string())),
                            };
                        }
                    }
                }
            }
        }
    }

    // Full viewport paint: if Mirror already had incremental mutations from earlier layout/rAF
    // queries before any viewport capture ran, rebuild it once cleanly from the final DOM state
    // so incremental-layout state from prior mutations cannot affect the first capture. A Mirror
    // freshly built from the current DOM without intervening mutations is already clean.
    if let Some(source) = layout.geometry_source() {
        if let Some(blitz) = source.as_any().downcast_ref::<BlitzGeometry>() {
            let needs_fresh_first_paint = blitz.had_incremental_sync.get()
                && RENDERER.with(|r| {
                    r.try_borrow().ok().is_some_and(|r| {
                        r.as_ref().is_some_and(|r| {
                            r.has_mirror(blitz.page) && r.live_fb_dom_version(blitz.page).is_none()
                        })
                    })
                });
            if needs_fresh_first_paint {
                RENDERER.with(|r| {
                    if let Ok(mut r) = r.try_borrow_mut() {
                        if let Some(r) = r.as_mut() {
                            r.forget_document(blitz.page);
                        }
                    }
                });
                blitz.reset_mirror_tracking();
                layout.invalidate_external_sync();
            }
        }
    }
    let source = layout.synced_geometry_source(dom)?;
    let page = source.as_any().downcast_ref::<BlitzGeometry>()?.page;
    RENDERER.with(|r| {
        let mut r = r.try_borrow_mut().ok()?;
        let r = r.as_mut()?;
        r.set_page_visited_urls(page, visited_urls);
        match r.paint_live_page(page, pyro_render::Area::Viewport, &opts) {
            Ok(painted) => {
                r.record_live_fb_meta(page, &opts, dom_version, sheet_generation, &painted);
                Some(Ok(pyro_render::LiveCapturePaint::Full { page, painted }))
            }
            Err(e) => Some(Err(e.to_string())),
        }
    })
}

/// Returns `(scene_hash, width, height)` if `dom`'s live Blitz document is up-to-date and
/// already has a cached `Painted` scene hash matching `area` and `layout`.
pub fn cached_live_scene_hash(
    dom: &Dom,
    layout: &Layout,
    area: pyro_render::Area,
    background: Option<[u8; 4]>,
    clip: Option<u64>,
    visited_urls: &[String],
    image_time_ms: f64,
) -> Option<(u64, u32, u32)> {
    let source = layout.synced_geometry_source(dom)?;
    let page = source.as_any().downcast_ref::<BlitzGeometry>()?.page;
    let v = layout.viewport();
    let (scroll_x, scroll_y) = (layout.scroll_x() as f64, layout.scroll_y() as f64);
    let opts = pyro_render::LivePaintOptions {
        width: v.width,
        height: v.height,
        dpr: v.device_scale_factor,
        scroll_x,
        scroll_y,
        background,
        clip,
        image_time_ms,
    };
    RENDERER.with(|r| {
        let mut r = r.try_borrow_mut().ok()?;
        let r = r.as_mut()?;
        r.set_page_visited_urls(page, visited_urls);
        r.cached_live_scene_hash(page, area, &opts)
    })
}

/// Paints `dom`'s already-synced live Blitz document directly into a `Send`
/// [`pyro_render::Painted`] display list on the browser thread so `RenderWorker`
/// only rasterizes and encodes it without maintaining a duplicate `BaseDocument`.
pub fn paint_page(
    dom: &Dom,
    layout: &Layout,
    area: pyro_render::Area,
    background: Option<[u8; 4]>,
    clip: Option<u64>,
    visited_urls: &[String],
    image_time_ms: f64,
) -> Option<Result<pyro_render::Painted, String>> {
    let source = layout.synced_geometry_source(dom)?;
    let page = source.as_any().downcast_ref::<BlitzGeometry>()?.page;
    let v = layout.viewport();
    let (scroll_x, scroll_y) = (layout.scroll_x() as f64, layout.scroll_y() as f64);
    let opts = pyro_render::LivePaintOptions {
        width: v.width,
        height: v.height,
        dpr: v.device_scale_factor,
        scroll_x,
        scroll_y,
        background,
        clip,
        image_time_ms,
    };
    RENDERER.with(|r| {
        let mut r = r.try_borrow_mut().ok()?;
        let r = r.as_mut()?;
        r.set_page_visited_urls(page, visited_urls);
        Some(r.paint_live_page(page, area, &opts).map_err(|e| e.to_string()))
    })
}

thread_local! {
    static IN_PDF_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Syncs `dom` to its Blitz mirror for `Page.printToPDF` without forcing a
/// pending print-to-screen viewport restore when the DOM/style state is unchanged.
pub fn sync_for_pdf(dom: &Dom, layout: &Layout) -> Option<()> {
    IN_PDF_SYNC.with(|f| {
        let prev = f.replace(true);
        let res = layout.synced_geometry_source(dom).map(|_| ());
        f.set(prev);
        res
    })
}

/// [`print_pdf`] up to the PDF writing ([`pyro_render::Renderer::write_pdf`],
/// which another thread can do).
pub fn paint_pdf(
    dom: &Dom,
    layout: &Layout,
    opts: &pyro_render::PdfOptions,
) -> Option<Result<pyro_render::PdfPaint, String>> {
    let source = IN_PDF_SYNC.with(|f| {
        let prev = f.replace(true);
        let res = layout.synced_geometry_source(dom);
        f.set(prev);
        res
    })?;
    let page = source.as_any().downcast_ref::<BlitzGeometry>()?.page;
    let v = layout.viewport();
    RENDERER.with(|r| {
        let mut r = r.try_borrow_mut().ok()?;
        Some(
            r.as_mut()?
                .paint_pdf_page(page, (v.width, v.height), v.device_scale_factor, opts)
                .map_err(|e| e.to_string()),
        )
    })
}

/// pyro: the request key of `document`'s font at `url` with the `cross-origin()` and `integrity()`
/// of the `url()` that names it (what `Layout` asked with: `LayoutBodyKey::new`).
fn font_request_key(
    document: &str,
    url: &str,
    crossorigin: Option<&str>,
    integrity: Option<&str>,
) -> pyro_dom::layout::LayoutBodyKey {
    let options = pyro_dom::layout::SubresourceOptions {
        crossorigin: crossorigin.map(str::to_owned),
        integrity: integrity.map(str::to_owned),
        ..Default::default()
    };
    pyro_dom::layout::LayoutBodyKey::new(document, url, &options, pyro_dom::layout::SubresourceKind::Font)
}

/// pyro: collects precomputed CSS Layout API snapshots from the browser-thread renderer for `page`.
pub fn collect_layout_worklets(
    page: u64,
) -> Vec<(u64, pyro_render::CustomLayoutSnapshot)> {
    RENDERER.with(|r| {
        let mut r = r.try_borrow_mut().ok()?;
        let r = r.as_mut()?;
        Some(r.collect_layout_worklets(page))
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    //! pyro-dom reads hot computed values typed (`StyleEngine::computed`) and
    //! hit tests from per-box derived data: both checked here against the
    //! serialized values and the stacking order.

    use std::cell::RefCell;
    use std::rc::Rc;

    use pyro_dom::layout::Layout;
    use pyro_dom::parse::{parse_document, DomRef};
    use pyro_dom::select::parse_selectors;
    use pyro_dom::style::{Display, UserSelect};
    use pyro_dom::{Dom, NodeId};

    struct NoFetch;
    impl pyro_render::Fetcher for NoFetch {
        fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
            done(Err(format!("{url}: offline")));
        }
    }

    fn page(html: &str) -> (DomRef, NodeId, Layout) {
        super::install(std::sync::Arc::new(NoFetch));
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", html);
        dom.borrow_mut().set_document_active(doc, true).unwrap();
        let mut layout = Layout::new(doc);
        layout.style_mut().discover_style_elements(&dom.borrow());
        (dom, doc, layout)
    }

    fn find(dom: &Dom, doc: NodeId, css: &str) -> NodeId {
        dom.query_selector(doc, &parse_selectors(css).unwrap()).unwrap().unwrap()
    }

    #[test]
    fn base_url_is_parsed_when_set_and_keeps_its_text() {
        use pyro_dom::layout::GeometrySource;
        let g = super::BlitzGeometry {
            page: 0,
            synced: Default::default(),
            undisplayed: Default::default(),
            undisplayed_populated: Default::default(),
            had_frames: Default::default(),
            last_canvas_placeholders: Default::default(),
            sheets: Default::default(),
            resources: Default::default(),
            scroll_stale: Default::default(),
            scroll_layout_stale: Default::default(),
            base_url: RefCell::new(super::BaseUrl::new(super::BLANK)),
            doc_base_cache: Default::default(),
            snapshot_base: RefCell::new(Default::default()),
            snapshot_quirks: Default::default(),
            snapshot_adopted_version: Default::default(),
            fetcher: RefCell::new(std::sync::Arc::new(NoFetch)),
            loader: RefCell::new(None),
            fetchers: Rc::new(|_| std::sync::Arc::new(NoFetch)),
            referenced_images: Default::default(),
            last_image_owners_stamp: Default::default(),
            last_interaction: Default::default(),
            uses_scroll_markers: Default::default(),
            last_doc_adopted: Default::default(),
            last_style_only: Default::default(),
            had_incremental_sync: Default::default(),
            last_track_style_changes: Default::default(),
            last_popover_anchors: Default::default(),
            mirror_dirty: Default::default(),
            has_inline_attr_fn: Default::default(),
            deferred_inert_version: Default::default(),
            inert_attr_cache: Default::default(),
        };
        assert_eq!(g.base_url.borrow().text, "about:blank");
        assert_eq!(g.base_url.borrow().parsed.as_ref().map(|u| u.as_str()), Some("about:blank"));
        // Navigation sets a new base; the text stays as given while links
        // resolve against the parsed (normalized) form.
        g.set_base_url("HTTP://Example.COM/a/b.html");
        let base = g.base_url.borrow();
        assert_eq!(base.text, "HTTP://Example.COM/a/b.html");
        let parsed = base.parsed.as_ref().unwrap();
        assert_eq!(parsed.join("s.css").unwrap().as_str(), "http://example.com/a/s.css");
        drop(base);
        g.set_base_url("not a url");
        assert!(g.base_url.borrow().parsed.is_none());
    }

    /// Each document loads what it is laid out with through the fetcher made
    /// from its own network, never another document's; a body arriving for
    /// one network identity lays out again only the documents of that one.
    #[test]
    fn documents_load_through_their_own_network() {
        use pyro_dom::layout::{LayoutBody, SubresourceBodies, SubresourceKind, SubresourceLoader, SubresourceOptions};
        use std::sync::{Arc, Mutex};

        struct Network(Arc<SubresourceBodies>);
        impl SubresourceLoader for Network {
            fn load(
                &self,
                _: &str,
                _: String,
                _: SubresourceKind,
                _: &SubresourceOptions,
                _: Box<dyn FnOnce(Result<LayoutBody, String>) + Send>,
            ) {
            }
            fn bodies(&self) -> &Arc<SubresourceBodies> {
                &self.0
            }
            fn document(&self) -> String {
                "D#L".into()
            }
        }
        type Seen = Arc<Mutex<Vec<(Option<usize>, String)>>>;
        /// Records each URL with the identity of the network it was made from.
        struct Recorder(Option<usize>, Seen);
        impl pyro_render::Fetcher for Recorder {
            fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
                self.1.lock().unwrap().push((self.0, url.clone()));
                done(Err(format!("{url}: offline")));
            }
        }
        let seen = Seen::default();
        let made = seen.clone();
        super::install_with(Rc::new(move |loader| {
            let identity = loader.map(|l| Arc::as_ptr(l.bodies()) as usize);
            std::sync::Arc::new(Recorder(identity, made.clone()))
        }));
        let document = |image: &str, network: Option<&Arc<SubresourceBodies>>| {
            let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
            let html = format!("<!doctype html><div style='width:9px;height:9px;background-image:url({image})'></div>");
            let doc = parse_document(&dom, "http://test/", &html);
            dom.borrow_mut().set_document_active(doc, true).unwrap();
            let mut layout = Layout::new(doc);
            layout.style_mut().discover_style_elements(&dom.borrow());
            if let Some(bodies) = network {
                layout.set_subresource_loader(Arc::new(Network(bodies.clone())));
            }
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            (dom, layout)
        };
        let (one, two) = (Arc::<SubresourceBodies>::default(), Arc::<SubresourceBodies>::default());
        let (dom_a, a) = document("http://one.test/a.png", Some(&one));
        let (dom_b, b) = document("http://two.test/b.png", Some(&two));
        let (_dom_c, _c) = document("http://none.test/c.png", None);
        let id = |bodies: &Arc<SubresourceBodies>| Some(Arc::as_ptr(bodies) as usize);
        assert_eq!(
            *seen.lock().unwrap(),
            [
                (id(&one), "http://one.test/a.png".to_owned()),
                (id(&two), "http://two.test/b.png".to_owned()),
                (None, "http://none.test/c.png".to_owned()),
            ]
        );
        let sync_both = || {
            a.synced_geometry_source(&dom_a.borrow());
            b.synced_geometry_source(&dom_b.borrow());
            std::mem::take(&mut *seen.lock().unwrap())
        };
        seen.lock().unwrap().clear();
        assert_eq!(sync_both(), [], "nothing changed: neither is laid out again");
        // A body arrived for the first identity: only its document is built
        // again (and asks again for what it lacks).
        one.arrived();
        assert_eq!(sync_both(), [(id(&one), "http://one.test/a.png".to_owned())]);
        two.arrived();
        assert_eq!(sync_both(), [(id(&two), "http://two.test/b.png".to_owned())]);
    }

    /// Two `@font-face` rules naming one URL with other `integrity()` or `cross-origin()` are two
    /// requests with their own outcomes: `FontFace.status` and canvas text read the request of the
    /// face asked about, never the plainest of the URL (the integrity-checked face failed where
    /// the plain one loaded: Chrome says `error` for it, and draws it with the fallback).
    #[test]
    fn fonts_of_one_url_are_looked_up_by_their_own_request() {
        use pyro_dom::geometry::FontLoad;
        use pyro_dom::layout::{LayoutBody, LayoutBodyKey, SubresourceBodies, SubresourceKind, SubresourceLoader, SubresourceOptions};
        use std::sync::Arc;

        struct Network(Arc<SubresourceBodies>);
        impl SubresourceLoader for Network {
            fn load(&self, _: &str, _: String, _: SubresourceKind, _: &SubresourceOptions, _: Box<dyn FnOnce(Result<LayoutBody, String>) + Send>) {}
            fn bodies(&self) -> &Arc<SubresourceBodies> { &self.0 }
            fn document(&self) -> String { "doc".into() }
        }
        let (dom, doc, layout) = page("<!doctype html><body></body>");
        let bodies = Arc::new(SubresourceBodies::default());
        layout.set_subresource_loader(Arc::new(Network(bodies.clone())));
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let _ = doc;
        let url = "http://f.test/a.ttf";
        let key = |crossorigin: Option<&str>, integrity: Option<&str>| {
            let options = SubresourceOptions {
                crossorigin: crossorigin.map(str::to_owned),
                integrity: integrity.map(str::to_owned),
                ..Default::default()
            };
            LayoutBodyKey::new("doc", url, &options, SubresourceKind::Font)
        };
        // The plain request loaded; the integrity-checked one failed its check; the credentialed
        // one is still in flight.
        let plain = key(None, None);
        let generation = bodies.start_request(&plain).unwrap();
        bodies.finish_request(plain, LayoutBody::local(url, b"font bytes".to_vec()), Some(generation));
        let checked = key(None, Some("sha256-AAAA"));
        let generation = bodies.start_request(&checked).unwrap();
        bodies.fail_request(&checked, Some(generation));
        bodies.start_request(&key(Some("use-credentials"), None)).unwrap();
        assert_eq!(layout.font_load(url, None, None), Some(FontLoad::Loaded));
        assert_eq!(layout.font_load(url, None, Some("sha256-AAAA")), Some(FontLoad::Failed));
        assert_eq!(layout.font_load(url, Some("use-credentials"), None), Some(FontLoad::Loading));
        assert!(layout.font_bytes(url, None, None).is_some());
        assert!(layout.font_bytes(url, None, Some("sha256-AAAA")).is_none(), "the failed request has no bytes to draw with");
        assert!(layout.font_bytes(url, Some("use-credentials"), None).is_none(), "still loading");
        // A request nobody made is not the plain one's.
        assert_eq!(layout.font_load(url, Some("anonymous"), None), Some(FontLoad::NotAsked));
    }

    #[test]
    fn removed_image_elements_release_layout_responses() {
        use pyro_dom::layout::{LayoutBody, LayoutBodyKey, SubresourceBodies, SubresourceKind, SubresourceLoader, SubresourceOptions};
        use std::sync::Arc;

        struct Network(Arc<SubresourceBodies>);
        impl SubresourceLoader for Network {
            fn load(&self, _: &str, _: String, _: SubresourceKind, _: &SubresourceOptions, _: Box<dyn FnOnce(Result<LayoutBody, String>) + Send>) {}
            fn bodies(&self) -> &Arc<SubresourceBodies> { &self.0 }
            fn document(&self) -> String { "doc".into() }
        }
        let (dom, doc, layout) = page("<!doctype html><body></body>");
        let parent = find(&dom.borrow(), doc, "body");
        let bodies = Arc::new(SubresourceBodies::default());
        layout.set_subresource_loader(Arc::new(Network(bodies.clone())));
        for batch in 0..100 {
            let mut images = Vec::new();
            for index in 0..100 {
                let url = format!("http://test/{batch}/{index}");
                let mut dom = dom.borrow_mut();
                let node = dom.create_element(doc, "img").unwrap();
                dom.set_attribute(node, "src", &url).unwrap();
                dom.append_child(parent, node).unwrap();
                let key = LayoutBodyKey::new("doc", &url, &Default::default(), SubresourceKind::Image);
                assert!(bodies.start(&key));
                bodies.image_dispatched(&key, Some("http://test/".into()), "origin".into());
                bodies.finish(key.clone(), LayoutBody::local(&url, vec![0; 2048]));
                images.push((node, key));
            }
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            for (node, key) in images {
                assert!(bodies.get(&key).is_some());
                dom.borrow_mut().remove_child(parent, node).unwrap();
            }
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            assert!(!bodies.has_images(), "removed batch {batch}");
        }
    }

    /// A body the layout's document never referenced (here one another renderer of the page, as
    /// the screenshot's, loaded into the shared store) stays through its syncs: the layout releases
    /// only what it referenced and no longer does.
    #[test]
    fn layout_keeps_image_bodies_it_never_referenced() {
        use pyro_dom::layout::{LayoutBody, LayoutBodyKey, SubresourceBodies, SubresourceKind, SubresourceLoader, SubresourceOptions};
        use std::sync::Arc;

        struct Network(Arc<SubresourceBodies>);
        impl SubresourceLoader for Network {
            fn load(&self, _: &str, _: String, _: SubresourceKind, _: &SubresourceOptions, _: Box<dyn FnOnce(Result<LayoutBody, String>) + Send>) {}
            fn bodies(&self) -> &Arc<SubresourceBodies> { &self.0 }
            fn document(&self) -> String { "doc".into() }
        }
        let (dom, doc, layout) = page("<!doctype html><body><p>text</p></body>");
        let body = find(&dom.borrow(), doc, "body");
        let bodies = Arc::new(SubresourceBodies::default());
        layout.set_subresource_loader(Arc::new(Network(bodies.clone())));
        let url = "http://test/embedded.jpg";
        let key = LayoutBodyKey::new("doc", url, &Default::default(), SubresourceKind::Image);
        assert!(bodies.start(&key));
        bodies.finish(key.clone(), LayoutBody::local(url, vec![0; 2048]));
        for text in ["one", "two", "three"] {
            let mut d = dom.borrow_mut();
            let p = d.create_element(doc, "p").unwrap();
            let t = d.create_text(doc, text).unwrap();
            d.append_child(p, t).unwrap();
            d.append_child(body, p).unwrap();
            drop(d);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            assert!(bodies.get(&key).is_some(), "dropped after the sync adding {text}");
        }
    }

    #[test]
    fn typed_computed_values_match_their_serialization() {
        let (dom, doc, layout) = page(
            r#"<!doctype html><html><head><style>
              .a { position: relative; z-index: 3; opacity: 0.5 }
              .b { position: absolute; transform: translateX(2px); isolation: isolate }
              .c { position: fixed; z-index: -2; user-select: none }
              .d { position: sticky; top: 0; -webkit-user-select: text }
              .e { display: contents; user-select: all }
              .f { display: inline-flex } .g { display: inline-grid } .h { display: inline-table }
              .i { display: inline-block; user-select: contain } .j { display: inline list-item }
              .k { display: grid } .l { display: table-header-group } .m { display: none }
              .n { opacity: 0.9999 } .o { z-index: 7 }
            </style></head><body>
            <div class=a><span class=b>b</span><p class=c>c</p></div>
            <div class=d><i class=e><b class=f>f</b></i><b class=g>g</b><b class=h>h</b></div>
            <ul><li id=li>x</li><li id=li2 style="display: block">y</li><li class=j>j</li></ul>
            <div class=k><span class=o>o</span><span class=i>i</span></div>
            <table><tbody class=l><tr id=tr><td>t</td></tr></tbody></table>
            <div class=m><div class=n>n</div></div>
            </body></html>"#,
        );
        let dom = dom.borrow();
        let style = layout.style();
        let mut checked = 0;
        for el in dom.query_selector_all(doc, &parse_selectors("*").unwrap()).unwrap() {
            let Some(c) = style.computed(&dom, el) else { continue };
            let value = |name: &str| style.stylo_value(&dom, el, name).unwrap();
            let display = value("display");
            assert_eq!(c.position.keyword(), value("position"), "{display}");
            assert_eq!(c.display_contents, display == "contents");
            assert_eq!(
                c.atomic_inline,
                matches!(display.as_str(), "inline-block" | "inline-flex" | "inline-grid" | "inline-table"),
                "{display}"
            );
            assert_eq!(
                c.table_row_or_group,
                matches!(
                    display.as_str(),
                    "table-row" | "table-row-group" | "table-header-group" | "table-footer-group"
                )
            );
            let expected = match display.as_str() {
                "none" => Display::None,
                "flex" | "inline-flex" => Display::Flex,
                "grid" | "inline-grid" => Display::Grid,
                _ => Display::Other,
            };
            assert_eq!(c.display, expected, "{display}");
            assert_eq!(c.block_flex_or_grid, matches!(display.as_str(), "flex" | "grid"), "{display}");
            assert_eq!(c.z_index, value("z-index").parse::<i32>().ok());
            assert_eq!(c.transformed, value("transform") != "none");
            assert_eq!(c.translucent, value("opacity").parse::<f64>().unwrap() < 1.0);
            assert_eq!(c.isolated, value("isolation") == "isolate");
            let select = match value("user-select").as_str() {
                "none" => UserSelect::None,
                "text" => UserSelect::Text,
                "all" => UserSelect::All,
                "contain" => UserSelect::Contain,
                _ => UserSelect::Auto,
            };
            assert_eq!(c.user_select, select);
            checked += 1;
        }
        assert!(checked > 20, "{checked} elements styled");
        // The UA display (read without allocating) against an author one.
        let c = |css: &str| style.computed(&dom, find(&dom, doc, css)).unwrap();
        assert!(!c("#li").author_display);
        assert!(c("#li2").author_display);
        assert_eq!(
            c(".j").author_display,
            style.stylo_value(&dom, find(&dom, doc, ".j"), "display").unwrap() != "list-item"
        );
        assert!(!c("#tr").author_display);
        assert!(!c("table").author_display);
        assert!(c(".l").author_display);
        assert!(c(".m").author_display);
    }

    #[test]
    fn hit_testing_follows_stacking_order_and_clips() {
        let (dom, doc, layout) = page(
            r#"<!doctype html><html><head><style>
              body { margin: 0; height: 600px }
              div { width: 100px; height: 100px }
              #low { position: absolute; left: 0; top: 0; z-index: 1 }
              #high { position: absolute; left: 50px; top: 0; z-index: 2 }
              #neg { position: absolute; left: 200px; top: 0; z-index: -1 }
              #flow { position: absolute; left: 200px; top: 0; z-index: 0; opacity: 0.5 }
              #clip { position: absolute; left: 0; top: 200px; overflow: hidden; width: 50px; height: 50px }
              #escape { position: fixed; left: 0; top: 200px; width: 100px; height: 20px }
              #ctx { position: absolute; left: 300px; top: 0; z-index: 5 }
              #deep { position: absolute; left: 0; top: 0; z-index: 100; width: 10px; height: 10px }
              #over { position: absolute; left: 300px; top: 0; z-index: 6; width: 50px; height: 50px }
            </style></head><body>
            <div id=low></div><div id=high></div><div id=neg></div><div id=flow></div>
            <div id=clip><div id=inner></div><div id=escape></div></div>
            <div id=ctx><div id=deep></div></div><div id=over></div>
            </body></html>"#,
        );
        let dom = dom.borrow();
        let at = |x: f64, y: f64| layout.element_from_point(&dom, x, y);
        let id = |css: &str| Some(find(&dom, doc, css));
        assert_eq!(at(25.0, 50.0), id("#low"));
        assert_eq!(at(75.0, 50.0), id("#high"), "z-index 2 over 1");
        assert_eq!(at(250.0, 50.0), id("#flow"), "z 0 over z -1");
        assert_eq!(at(25.0, 230.0), id("#inner"));
        assert_eq!(at(75.0, 230.0), id("body"), "clipped by #clip's overflow");
        assert_eq!(at(75.0, 210.0), id("#escape"), "fixed escapes the clip");
        assert_eq!(at(5.0, 205.0), id("#escape"), "a later fixed box paints above");
        assert_eq!(at(305.0, 5.0), id("#over"), "z 100 is atomic inside its z 5 context");
        // Hit tests of the same layout read the per-box data again.
        assert_eq!(at(305.0, 5.0), id("#over"));
        assert_eq!(at(75.0, 50.0), id("#high"));
        assert_eq!(at(75.0, 230.0), id("body"));
    }

    #[test]
    fn has_slotted_replace_all() {
        super::install(std::sync::Arc::new(NoFetch));
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = pyro_dom::parse::parse_html_unsafe(
            &dom,
            r#"<!doctype html><html><body><div id="test"><template shadowrootmode="open"><style>slot { color: rgb(0, 0, 255); } slot:has-slotted { color: rgb(0, 255, 0); }</style><slot></slot></template></div></body></html>"#,
        );
        dom.borrow_mut().set_document_active(doc, true).unwrap();
        let mut layout = Layout::new(doc);
        layout.style_mut().discover_style_elements(&dom.borrow());
        let (host, slot) = {
            let d = dom.borrow();
            let host = find(&d, doc, "#test");
            let root = d.shadow_root(host).unwrap().unwrap();
            let slot = d.query_selector(root, &parse_selectors("slot").unwrap()).unwrap().unwrap();
            (host, slot)
        };
        let color = |layout: &Layout| layout.computed_style_value(&dom.borrow(), slot, "color");
        assert_eq!(color(&layout), "rgb(0, 0, 255)", "initial");
        let child = dom.borrow_mut().create_element(doc, "div").unwrap();
        dom.borrow_mut().replace_all(host, Some(child)).unwrap();
        assert_eq!(color(&layout), "rgb(0, 255, 0)", "after replace_all(child)");
        dom.borrow_mut().replace_all(host, None).unwrap();
        assert_eq!(color(&layout), "rgb(0, 0, 255)", "after replace_all(None)");
    }

    #[test]
    #[ignore = "microbenchmark: run with --release -- --ignored --nocapture"]
    fn bench_layout_hot_paths() {
        use std::time::Instant;
        super::install(std::sync::Arc::new(NoFetch));

        let mut body = String::from("<style>div{margin:1px;padding:1px}.box{width:100px;height:20px}.hide{display:none}</style>");
        for i in 0..300 {
            body.push_str(&format!("<div id='d{i}' class='box'>item {i}</div>"));
        }
        body.push_str("<div id='hidden' class='hide'>");
        for i in 0..100 {
            body.push_str(&format!("<span id='h{i}'>h{i}</span>"));
        }
        body.push_str("</div>");
        let html = format!("<!doctype html><html><body>{body}</body></html>");

        // 1. Initial sync with focused element
        let t0 = Instant::now();
        for _ in 0..50 {
            let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
            let doc = parse_document(&dom, "http://test/", &html);
            dom.borrow_mut().set_document_active(doc, true).unwrap();
            let target = find(&dom.borrow(), doc, "#d10");
            let _ = dom.borrow_mut().set_focused(doc, Some(target));
            let mut layout = Layout::new(doc);
            layout.style_mut().discover_style_elements(&dom.borrow());
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let initial_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Shared doc for incremental benchmarks
        let dom: DomRef = Rc::new(RefCell::new(Dom::new()));
        let doc = parse_document(&dom, "http://test/", &html);
        dom.borrow_mut().set_document_active(doc, true).unwrap();
        let mut layout = Layout::new(doc);
        layout.style_mut().discover_style_elements(&dom.borrow());
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let target = find(&dom.borrow(), doc, "#d10");
        let container = find(&dom.borrow(), doc, "#d20");

        // 2. Fast DOM changes (plain attribute mutation)
        let t1 = Instant::now();
        for i in 0..500u32 {
            let val = i.to_string();
            dom.borrow_mut().set_attribute(target, "data-i", &val).unwrap();
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let fast_ms = t1.elapsed().as_secs_f64() * 1000.0;

        // 3. Delta sync (insert/remove child -> render_delta_light + frame_table)
        let t2 = Instant::now();
        for i in 0..200u32 {
            let span = dom.borrow_mut().create_element(doc, "span").unwrap();
            dom.borrow_mut().append_child(container, span).unwrap();
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            if i % 2 == 0 {
                dom.borrow_mut().remove_child(container, span).unwrap();
                assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            }
        }
        let delta_ms = t2.elapsed().as_secs_f64() * 1000.0;

        // 4. Fallback rebuild (has_mirror && same_base, e.g. adopted sheet version bump)
        let t3 = Instant::now();
        for i in 0..100u32 {
            let css = format!(".box {{ border-width: {}px; }}", (i % 3) + 1);
            layout.style_mut().set_adopted(doc, vec![(1, Rc::from(css.as_str()))]);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let rebuild_ms = t3.elapsed().as_secs_f64() * 1000.0;

        // 5. Undisplayed computed style reads
        let hidden_nodes: Vec<NodeId> = (0..100)
            .map(|i| find(&dom.borrow(), doc, &format!("#h{i}")))
            .collect();
        let t4 = Instant::now();
        for _ in 0..50 {
            for &n in &hidden_nodes {
                let _ = layout.computed_style_value(&dom.borrow(), n, "color");
            }
        }
        let undisplayed_ms = t4.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "BENCH initial_sync_50={initial_ms:.2}ms fast_dom_500={fast_ms:.2}ms delta_200={delta_ms:.2}ms fallback_rebuild_100={rebuild_ms:.2}ms undisplayed_5000={undisplayed_ms:.2}ms"
        );
    }

    #[test]
    #[ignore = "microbenchmark: run with --release -- --ignored --nocapture"]
    fn bench_round1_all_paths() {
        use pyro_dom::layout::{LayoutBody, LayoutBodyKey, SubresourceBodies, SubresourceKind, SubresourceLoader, SubresourceOptions};
        use std::sync::Arc;
        use std::time::Instant;
        super::install(Arc::new(NoFetch));

        let mut body = String::from("<style id='s0'>div{margin:1px;padding:1px}.box{width:100px;height:20px}.box:hover{color:red}.box:focus{outline:1px solid blue}.hide{display:none}</style>");
        for i in 0..300 {
            body.push_str(&format!("<div id='d{i}' class='box'>item {i}</div>"));
        }
        let html = format!("<!doctype html><html><body>{body}</body></html>");

        // 1a. Viewport resize (exact baseline methodology: default screen_width=None)
        let (dom, _doc, mut layout) = page(&html);
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let t = Instant::now();
        for i in 0..100u32 {
            let mut vp = layout.viewport().clone();
            vp.width = 800 + (i % 2) * 10;
            layout.set_viewport(vp);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let viewport_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 1a-fixed. Viewport resize with fixed screen dimensions (100 syncs)
        let (dom, _doc, mut layout) = page(&html);
        let mut init_vp = layout.viewport().clone();
        init_vp.screen_width = Some(1920);
        init_vp.screen_height = Some(1080);
        layout.set_viewport(init_vp);
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let t = Instant::now();
        for i in 0..100u32 {
            let mut vp = layout.viewport().clone();
            vp.width = 800 + (i % 2) * 10;
            layout.set_viewport(vp);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let viewport_fixed_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 1b. Adopted stylesheet in-place edits (100 syncs)
        let (dom, doc, mut layout) = page(&html);
        layout.style_mut().set_adopted(doc, vec![(1, Rc::from(".box { border-width: 1px; }"))]);
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let t = Instant::now();
        for i in 0..100u32 {
            let css = format!(".box {{ border-width: {}px; }}", (i % 3) + 1);
            layout.style_mut().set_adopted(doc, vec![(1, Rc::from(css.as_str()))]);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let adopted_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 2. Interaction hover/focus/active syncs (200 syncs)
        let (dom, doc, layout) = page(&html);
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let d10 = find(&dom.borrow(), doc, "#d10");
        let d11 = find(&dom.borrow(), doc, "#d11");
        let t = Instant::now();
        for i in 0..200u32 {
            let target = if i % 2 == 0 { Some(d10) } else { Some(d11) };
            dom.borrow_mut().set_hovered(doc, target).unwrap();
            let _ = dom.borrow_mut().set_focused(doc, target);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let interaction_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 3. First viewport capture after initial layout query (20 fresh pages)
        let t = Instant::now();
        for _ in 0..20 {
            let (dom, _doc, layout) = page(&html);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            let painted = super::paint_viewport_capture(&dom.borrow(), &layout, None, &[], 0.0);
            assert!(painted.is_some_and(|r| r.is_ok()));
        }
        let first_capture_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 4. Parent delta sync on page with 4 heavy iframes (100 syncs)
        let mut iframe_body = String::from("<style>div{margin:1px}</style>");
        for i in 0..4 {
            iframe_body.push_str(&format!("<iframe id='f{i}'></iframe>"));
        }
        iframe_body.push_str("<div id='host'></div>");
        let iframe_html = format!("<!doctype html><html><body>{iframe_body}</body></html>");
        let (dom, doc, layout) = page(&iframe_html);
        let child_html = format!("<!doctype html><html><body>{}</body></html>", "<p>frame content line</p>".repeat(400));
        for i in 0..4 {
            let f = find(&dom.borrow(), doc, &format!("#f{i}"));
            dom.borrow_mut().set_frame_document(
                f,
                Some(pyro_dom::FrameDocument {
                    document_url: None,
                    html: child_html.clone(),
                    url: format!("http://test/frame/{i}"),
                    scroll: (0.0, 0.0),
                    client: format!("F{i}"),
                    frames: Default::default(),
                    sheets: Default::default(),
                    highlights: Vec::new(),
                    vertical_scroll_disabled: false,
                    xml_document: false,
                }),
            );
        }
        let host = find(&dom.borrow(), doc, "#host");
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let t = Instant::now();
        for i in 0..100u32 {
            let span = dom.borrow_mut().create_element(doc, "span").unwrap();
            dom.borrow_mut().append_child(host, span).unwrap();
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            if i % 2 == 0 {
                dom.borrow_mut().remove_child(host, span).unwrap();
                assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
            }
        }
        let delta_iframes_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 5. <style> CSSOM text edit (200 syncs)
        let (dom, doc, mut layout) = page(&html);
        let s0 = find(&dom.borrow(), doc, "#s0");
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let t = Instant::now();
        for i in 0..200u32 {
            let css = format!("div{{margin:1px;padding:1px}}.box{{width:100px;height:20px;border-width:{}px}}", (i % 3) + 1);
            layout.style_mut().set_sheet_text(s0, &css);
            assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        }
        let style_cssom_ms = t.elapsed().as_secs_f64() * 1000.0;

        // 6. images_pending with 20 loaded CSS background images (10000 checks)
        struct ImgNet {
            bodies: Arc<SubresourceBodies>,
            asked: Vec<LayoutBodyKey>,
        }
        impl SubresourceLoader for ImgNet {
            fn load(&self, _: &str, _: String, _: SubresourceKind, _: &SubresourceOptions, _: Box<dyn FnOnce(Result<LayoutBody, String>) + Send>) {}
            fn bodies(&self) -> &Arc<SubresourceBodies> { &self.bodies }
            fn document(&self) -> String { "doc".into() }
            fn asked_images(&self) -> Option<Vec<LayoutBodyKey>> { Some(self.asked.clone()) }
        }
        let mut img_body = String::new();
        let bodies = Arc::new(SubresourceBodies::default());
        let mut asked = Vec::new();
        for i in 0..20 {
            let url = format!("http://test/bg/{i}.png");
            img_body.push_str(&format!("<div style='width:10px;height:10px;background-image:url({url})'></div>"));
            let key = LayoutBodyKey::new("doc", &url, &Default::default(), SubresourceKind::Image);
            let _ = bodies.start(&key);
            bodies.finish(key.clone(), LayoutBody::local(&url, vec![0; 64]));
            asked.push(key);
        }
        let (dom, _doc, layout) = page(&format!("<!doctype html><html><body>{img_body}</body></html>"));
        layout.set_subresource_loader(Arc::new(ImgNet { bodies, asked }));
        assert!(layout.synced_geometry_source(&dom.borrow()).is_some());
        let t = Instant::now();
        let mut any_pending = false;
        for _ in 0..10_000 {
            any_pending |= layout.images_pending_as_laid_out();
        }
        assert!(!any_pending);
        let images_pending_ms = t.elapsed().as_secs_f64() * 1000.0;

        eprintln!(
            "BENCH_R1 viewport_resize_100={viewport_ms:.2}ms viewport_fixed_100={viewport_fixed_ms:.2}ms adopted_edit_100={adopted_ms:.2}ms interaction_200={interaction_ms:.2}ms first_capture_20={first_capture_ms:.2}ms delta_iframes_100={delta_iframes_ms:.2}ms style_cssom_200={style_cssom_ms:.2}ms images_pending_10k={images_pending_ms:.2}ms"
        );
    }

    #[test]
    fn incremental_viewport_and_adopted_sheet_edits_match_styles_and_boxes() {
        let (dom, doc, mut layout) = page(
            r#"<!doctype html><html><head><style id="s0">
              #box { width: 100px; height: 20px; color: rgb(1, 2, 3); }
              @media (min-width: 900px) { #box { width: 250px; } }
              @media (prefers-color-scheme: dark) { #box { color: rgb(200, 200, 200); } }
              #box:hover { color: rgb(255, 0, 0); }
              #box:focus { height: 40px; }
            </style></head><body><div id="box">hi</div></body></html>"#,
        );
        let box_el = find(&dom.borrow(), doc, "#box");
        let style_el = find(&dom.borrow(), doc, "#s0");
        let mut vp = layout.viewport().clone();
        vp.width = 800;
        vp.screen_width = Some(1920);
        vp.screen_height = Some(1080);
        layout.set_viewport(vp.clone());
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).width, 100.0);

        // Incremental viewport resize triggers @media (min-width: 900px)
        vp.width = 960;
        layout.set_viewport(vp.clone());
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).width, 250.0);

        // Incremental color-scheme toggle triggers @media (prefers-color-scheme: dark)
        vp.color_scheme = pyro_dom::media::ColorScheme::Dark;
        layout.set_viewport(vp.clone());
        assert_eq!(layout.computed_style_value(&dom.borrow(), box_el, "color"), "rgb(200, 200, 200)");

        // Adopted stylesheet add (fallback) then in-place edit (fast path) then remove (fallback)
        layout.style_mut().set_adopted(doc, vec![(1, Rc::from("#box { height: 55px; }"))]);
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).height, 55.0);
        layout.style_mut().set_constructed_text(1, "#box { height: 77px; }");
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).height, 77.0);
        layout.style_mut().set_adopted(doc, vec![]);
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).height, 20.0);

        // <style> CSSOM edit via zero-copy sync_dom_fast
        layout.style_mut().set_sheet_text(style_el, "#box { width: 123px; height: 33px; } #box:hover { color: rgb(255, 0, 0); } #box:focus { height: 40px; }");
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).width, 123.0);
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).height, 33.0);

        // Interaction-only syncs (hover + focus) without redundant document resolve
        dom.borrow_mut().set_hovered(doc, Some(box_el)).unwrap();
        assert_eq!(layout.computed_style_value(&dom.borrow(), box_el, "color"), "rgb(255, 0, 0)");
        let _ = dom.borrow_mut().set_focused(doc, Some(box_el));
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).height, 40.0);
        dom.borrow_mut().set_hovered(doc, None).unwrap();
        let _ = dom.borrow_mut().set_focused(doc, None);
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), box_el).height, 33.0);
    }

    #[test]
    fn phase2_fast_paths_preserve_correctness() {
        use pyro_dom::media::Viewport;
        let (dom, doc, mut layout) = page(
            r#"<!doctype html><html><head><style id='s'>.box { width: 50%; height: 20px }</style></head>
               <body style='margin:0'><div id='a' class='box'>hello</div></body></html>"#,
        );
        let a = find(&dom.borrow(), doc, "#a");

        // 1. Window resize (fixed screen size) updates layout geometry incrementally.
        let mut vp = Viewport::new(800, 600);
        vp.screen_width = Some(1920);
        vp.screen_height = Some(1080);
        layout.set_viewport(vp.clone());
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), a).width, 400.0);
        vp.width = 1000;
        layout.set_viewport(vp);
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), a).width, 500.0);

        // 2. Adopted stylesheet text edit updates computed style incrementally.
        layout.style_mut().set_adopted(doc, vec![(1, Rc::from("#a { height: 30px; }"))]);
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), a).height, 30.0);
        layout.style_mut().set_constructed_text(1, "#a { height: 45px; }");
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), a).height, 45.0);

        // 3. Inert data-* attribute short-circuit defers sync and catches up when a stylesheet later selects it.
        dom.borrow_mut().set_attribute(a, "data-deferred", "yes").unwrap();
        assert_eq!(layout.bounding_client_rect(&dom.borrow(), a).height, 45.0);
        let src = layout.geometry_source().unwrap().clone();
        let blitz = src.as_any().downcast_ref::<super::BlitzGeometry>().unwrap();
        assert!(
            blitz.deferred_inert_version.get().is_some(),
            "inert data-* attr should short-circuit without syncing Blitz"
        );
        let s = find(&dom.borrow(), doc, "#s");
        layout.style_mut().set_sheet_text(s, ".box { width: 50%; height: 20px } [data-deferred=yes] { height: 77px !important; }");
        assert_eq!(
            layout.bounding_client_rect(&dom.borrow(), a).height,
            77.0,
            "deferred inert attr must be flushed when stylesheet changes"
        );
        assert!(
            blitz.deferred_inert_version.get().is_none(),
            "deferred inert version should clear after flushing"
        );

        // 4. DirtyTile viewport capture works with adoptedStyleSheets.
        let text = dom.borrow().first_child(a).unwrap().unwrap();
        let first = super::paint_viewport_capture(&dom.borrow(), &layout, None, &[], 0.0);
        assert!(matches!(first, Some(Ok(pyro_render::LiveCapturePaint::Full { .. }))));
        dom.borrow_mut().set_char_data(text, "world").unwrap();
        let second = super::paint_viewport_capture(&dom.borrow(), &layout, None, &[], 0.0);
        assert!(
            matches!(second, Some(Ok(pyro_render::LiveCapturePaint::Tile(_)))),
            "adoptedStyleSheets page should use DirtyTile capture"
        );
    }

    #[test]
    fn per_element_generated_pseudo_and_inline_display_match_style() {
        let (dom, doc, layout) = page(
            r#"<!doctype html><html><head><style>
              .pseudo::before { content: "prefix"; }
              .flex { display: flex; }
            </style></head><body>
              <button id=a class=pseudo>One</button>
              <button id=b>Two</button>
              <span id=sp>inline</span>
              <div id=dv>block</div>
              <div class=flex><span id=flex_item>blockified</span></div>
            </body></html>"#,
        );
        let dom = dom.borrow();
        let style = layout.style();
        let a = find(&dom, doc, "#a");
        let b = find(&dom, doc, "#b");
        let sp = find(&dom, doc, "#sp");
        let dv = find(&dom, doc, "#dv");
        let flex_item = find(&dom, doc, "#flex_item");

        assert!(style.may_have_generated_before_after(&dom));
        assert!(style.element_has_generated_before_after(&dom, a));
        assert!(!style.element_has_generated_before_after(&dom, b));
        assert!(!style.element_has_generated_before_after(&dom, sp));

        assert!(style.is_inline_display(&dom, sp));
        assert!(!style.is_inline_display(&dom, dv));
        assert!(!style.is_inline_display(&dom, flex_item));
    }

    #[test]
    fn stacking_only_and_text_input_value_edits_keep_geometry_generation() {
        let (dom, doc, layout) = page(
            r#"<!doctype html><html><head><style>
              #box { position: relative; width: 100px; height: 40px; z-index: 1; }
              #txt { width: 160px; }
              #ph { width: 160px; }
              #btn { width: auto; }
            </style></head><body>
              <div id=box>box</div>
              <input id=txt type=text value="alpha">
              <input id=ph type=text placeholder="Hint">
              <input id=btn type=button value="Go">
            </body></html>"#,
        );
        let geo_gen = |dom: &Dom| layout.synced_geometry_source(dom).unwrap().geometry_generation();
        let (bx, txt, ph, btn) = {
            let d = dom.borrow();
            (find(&d, doc, "#box"), find(&d, doc, "#txt"), find(&d, doc, "#ph"), find(&d, doc, "#btn"))
        };
        let _ = layout.client_rect(&dom.borrow(), bx);
        let gen0 = geo_gen(&dom.borrow());
        assert!(gen0 > 0);

        // No-op query does not bump geometry generation.
        let _ = layout.client_rect(&dom.borrow(), bx);
        assert_eq!(geo_gen(&dom.borrow()), gen0);

        // Stacking-context-only change (`z-index`, `opacity`) skips relayout.
        dom.borrow_mut().set_attribute(bx, "style", "z-index: 5; opacity: 0.7;").unwrap();
        let _ = layout.client_rect(&dom.borrow(), bx);
        assert_eq!(geo_gen(&dom.borrow()), gen0, "stacking-only change should not bump geometry_generation");

        // Non-empty -> non-empty text <input value="..."> edit avoids relayout.
        dom.borrow_mut().set_attribute(txt, "value", "beta").unwrap();
        let _ = layout.client_rect(&dom.borrow(), txt);
        assert_eq!(geo_gen(&dom.borrow()), gen0, "text input value edit should not bump geometry_generation");

        // Empty -> non-empty (:placeholder-shown transition) preserves full layout.
        dom.borrow_mut().set_attribute(ph, "value", "filled").unwrap();
        let _ = layout.client_rect(&dom.borrow(), ph);
        assert!(geo_gen(&dom.borrow()) > gen0, ":placeholder-shown transition must run layout");

        let gen1 = geo_gen(&dom.borrow());
        // Button input value edit changes button label width -> runs layout.
        dom.borrow_mut().set_attribute(btn, "value", "Submit Form").unwrap();
        let _ = layout.client_rect(&dom.borrow(), btn);
        assert!(geo_gen(&dom.borrow()) > gen1, "button input value edit must run layout");
    }

    #[test]
    fn text_only_flush_handles_flex_grid_and_table_cell_definite_width() {
        let (dom, doc, layout) = page(
            r#"<!doctype html><html><head><style>
              .flex { display: flex; width: 300px; }
              .grid { display: grid; width: 300px; }
              .cell { display: table-cell; width: 300px; }
              .item { width: 200px; min-width: 0; font: 14px sans-serif; }
            </style></head><body>
              <div class=flex><div id=f class=item>A</div></div>
              <div class=grid><div id=g class=item>B</div></div>
              <div class=cell><div id=t class=item>C</div></div>
            </body></html>"#,
        );
        let geo_gen = |dom: &Dom| layout.synced_geometry_source(dom).unwrap().geometry_generation();
        let (f, g, t) = {
            let d = dom.borrow();
            (find(&d, doc, "#f"), find(&d, doc, "#g"), find(&d, doc, "#t"))
        };
        let _ = layout.client_rect(&dom.borrow(), f);
        let gen0 = geo_gen(&dom.borrow());
        assert!(gen0 > 0);

        for (node, new_text) in [(f, "A1"), (g, "B2"), (t, "C3")] {
            let text_node = dom.borrow().children(node).unwrap().next().unwrap();
            dom.borrow_mut().set_text_content(text_node, new_text).unwrap();
            let _ = layout.client_rect(&dom.borrow(), node);
            assert_eq!(
                geo_gen(&dom.borrow()),
                gen0,
                "single-line text edit inside definite-width container should take text-only fast path"
            );
        }
    }

    #[test]
    fn fused_hover_sync_applies_hover_styles_in_single_resolve() {
        let (dom, doc, layout) = page(
            r#"<!doctype html><html><head><style>
              #btn { width: 80px; height: 30px; background: red; }
              #btn:hover { width: 120px; background: blue; }
            </style></head><body><button id=btn>Hi</button></body></html>"#,
        );
        let geo_gen = |dom: &Dom| layout.synced_geometry_source(dom).unwrap().geometry_generation();
        let btn = find(&dom.borrow(), doc, "#btn");
        assert_eq!(layout.client_rect(&dom.borrow(), btn).unwrap().width, 80.0);
        let gen0 = geo_gen(&dom.borrow());

        dom.borrow_mut().set_hovered(doc, Some(btn));
        assert_eq!(layout.client_rect(&dom.borrow(), btn).unwrap().width, 120.0);
        assert_eq!(
            geo_gen(&dom.borrow()) - gen0,
            1,
            "hover transition should resolve once via fused sync"
        );
        assert_eq!(layout.computed_style_value(&dom.borrow(), btn, "background-color"), "rgb(0, 0, 255)");
    }
}

fn external_quads(q: pyro_render::BoxQuads) -> pyro_dom::layout::ExternalQuads {
    pyro_dom::layout::ExternalQuads {
        border: q.border,
        transformed: q.transformed,
        border_widths: q.border_widths,
        padding: q.padding,
        margin: q.margin,
        width: q.width,
        height: q.height,
        fragments: q.fragments,
        fixed: q.fixed,
    }
}
