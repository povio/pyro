//! Per-page binding state shared by every realm (main world + isolated
//! worlds) that exposes the page's DOM.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pyro_dom::events::{ListenerHandle, TargetKey};
pub use pyro_dom::iframe::IframeAttribute;
use pyro_dom::parse::DomRef;
use pyro_dom::select::SelectorCache;
use pyro_dom::{Dom, NodeId};
use pyro_js::{IdentityKey, Persistent, RealmId, WeakRealm};
use rustc_hash::{FxHashMap, FxHashSet};

thread_local! {
    /// Child frames whose `resize` is queued, for the next rendering update's resize steps
    /// ([`PageDom::run_pending_frame_resizes`]).
    static PENDING_FRAME_RESIZES: RefCell<Vec<std::rc::Weak<PageDom>>> = const { RefCell::new(Vec::new()) };
    /// Child frames whose media query `change` events are queued for Step 10 of the rendering
    /// update ([`PageDom::run_pending_media_queries`]), after Step 9 scroll steps.
    static PENDING_MEDIA_QUERIES: RefCell<Vec<std::rc::Weak<PageDom>>> = const { RefCell::new(Vec::new()) };
}

static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

/// The browser's origin-keyed agent clusters are partitioned by browsing context group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentClusterGroup(u64);

impl Default for AgentClusterGroup {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentCluster {
    group: AgentClusterGroup,
    origin: std::sync::Arc<str>,
}

/// High bit marks identity keys of non-node event targets / events.
pub(crate) const OTHER_NS: u64 = 1 << 63;
pub(crate) const EVENT_NS: u64 = 1 << 62;

/// Most encoded image bytes a document keeps for canvas use.
pub const MAX_IMAGE_BYTES_KEPT: usize = 64 * 1024 * 1024;
/// Most decoded image bytes a document keeps cached for canvas use: images
/// decoded past it are decoded again on each use.
pub const MAX_IMAGE_DECODED_KEPT: usize = 256 * 1024 * 1024;

/// pyro: most entries of a document's list of available images ([`PageDom::remember_available_image`]).
const MAX_AVAILABLE_IMAGES: usize = 64;
/// pyro: most encoded bytes the list of available images keeps for canvas use.
const MAX_AVAILABLE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// pyro: what a completed image request gave (HTML "list of available images"): an `<img>` that
/// asks for the same URL in the same CORS mode has it at once.
#[derive(Clone)]
pub struct AvailableImage {
    pub request_referrer: Option<(pyro_net::ReferrerPolicy, Option<pyro_net::Url>, Option<String>)>,
    /// The natural size (a raster image's, or an SVG's with natural dimensions).
    pub natural: Option<(f64, f64)>,
    /// The size an SVG reports when it has no natural size of its own.
    pub reported: Option<(f64, f64)>,
    /// A raster image's encoded bytes and whether its pixels may be read back.
    pub bytes: Option<(std::sync::Arc<pyro_raster::SourceLease>, bool)>,
    /// URL `#fragment` from the final response URL, used for SVG `:target` selection.
    pub fragment: Option<String>,
    /// Whether the loaded image is animated (`:animated-image`).
    pub animated: bool,
}

/// A loaded `<img>`'s encoded bytes ([`PageDom::set_image_bytes`]).
struct ImageBytes {
    bytes: std::sync::Arc<pyro_raster::SourceLease>,
    clean: bool,
    fragment: Option<String>,
    /// The decoded pixels once a canvas used them (`Some(None)`: they do
    /// not decode).
    decoded: Option<Option<pyro_canvas::Bitmap>>,
    /// pyro: `decoded` was turned as the image's EXIF orientation says.
    decoded_oriented: bool,
}

impl ImageBytes {
    /// The bytes this entry counts: (encoded, decoded and cached).
    fn counted(&self) -> (usize, usize) {
        (self.bytes.bytes().len(), self.decoded.as_ref().and_then(Option::as_ref).map_or(0, |b| b.byte_len()))
    }
}

pub struct PageDom {
    /// Cookie Store uses the environment creation URL even after a history update.
    pub(crate) cookie_creation_url: std::cell::OnceCell<String>,
    pub dom: DomRef,
    id: u64,
    /// Stable ID used for `[SameObject]` Window attribute keys (`navigator`, `screen`, ...),
    /// preserved across initial `about:blank` Window reuse (`adopt_window`).
    same_object_id: Cell<u64>,
    /// Set by `adopt_window` so `[SameObject]` wrappers created on the initial `about:blank`
    /// document forward to the adopting document instead of reading the disposed placeholder.
    adopted_into: RefCell<std::rc::Weak<PageDom>>,
    disposed: Cell<bool>,
    /// True once this document was replaced in its navigable by another document
    /// (HTML "active document": such a document is no longer active even while lingering).
    navigated_away: Cell<bool>,
    /// True once this document has a `fetch` or `font` preload queued (`Preloads::add_fetched`),
    /// so `claim_preload_resource` skips the event-loop hop when no claimable preload exists.
    has_claimable_preload: Cell<bool>,
    /// SVG `<use>` elements with an instance, and a fingerprint of what each
    /// mirrors (`svg_use`).
    pub(crate) use_hosts: RefCell<Vec<(NodeId, u64)>>,
    /// HTML `<form>` past names map: `(form -> (name -> element))`.
    pub(crate) form_past_names: RefCell<rustc_hash::FxHashMap<NodeId, rustc_hash::FxHashMap<String, NodeId>>>,
    pub(crate) form_named_cache: RefCell<rustc_hash::FxHashMap<NodeId, (u64, std::rc::Rc<crate::collections::FormNamedIndex>)>>,
    /// [`PageDom::detach`] ran (`dispose` sets it too).
    detached: Cell<bool>,
    /// The document is a child frame's initial about:blank one, whose Window
    /// its first same-origin document reuses (HTML "navigate", Window reuse):
    /// its realm's `document` is an accessor of the page it shows, not a
    /// constant ([`crate::adopt_window`]).
    reusable_window: Cell<bool>,
    /// The frame's `src` asked for about:blank, served by this document:
    /// once loaded it counts as a committed about:blank navigation.
    blank_requested: Cell<bool>,
    /// Navigations of the document's frame this document started (links,
    /// forms, `location`, `navigation.navigate`): a form submission whose
    /// `formdata` event started one is dropped (`form_submission`).
    navigation_requests: Cell<u32>,
    document: Cell<NodeId>,
    scripting_disabled: Cell<bool>,
    /// The sandboxed auxiliary navigation browsing context flag: a sandboxed frame without
    /// `allow-popups` (or inside one) opens no new window. Set by the embedder.
    popups_sandboxed: Cell<bool>,
    /// The sandboxed navigation browsing context flag (any `sandbox`): the document navigates no
    /// browsing context but its own and its descendants'. Set by the embedder.
    navigation_sandboxed: Cell<bool>,
    /// The sandboxed `document.domain` browsing context flag (any sandbox): setting
    /// `document.domain` throws. Set by the embedder.
    document_domain_sandboxed: Cell<bool>,
    /// Explicit domain set via `document.domain = ...` (`None` until set);
    /// shared (`Rc`) across documents that alias the same origin (`about:blank`, `about:srcdoc`).
    document_domain: RefCell<Rc<RefCell<Option<String>>>>,
    /// The sandboxed automatic features browsing context flag (no `allow-scripts`): media autoplay is disabled.
    automatic_features_sandboxed: Cell<bool>,
    /// The sandboxed forms browsing context flag (no `allow-forms`): forms submit nothing.
    /// Set by the embedder.
    forms_sandboxed: Cell<bool>,
    /// The sandboxed storage access browsing context flag (`Sandbox::storage_access_blocked`).
    storage_access_sandboxed: Cell<bool>,
    /// The sandboxed presentation browsing context flag (`Sandbox::presentation_blocked`).
    presentation_sandboxed: Cell<bool>,
    /// Digital Credentials' one request in flight per top-level traversable: the requesting document and the request's
    /// id. Meaningful on a top-level page only (`credentials.rs` `dcAcquire`).
    pub(crate) digital_request: RefCell<Option<(std::rc::Weak<PageDom>, u64)>>,
    /// Cancel hook for an active Digital Credentials request on this document (`credentials.rs`).
    pub(crate) digital_watch: RefCell<Option<(u64, pyro_js::WeakRealm, pyro_js::Persistent)>>,
    /// The document's origin is opaque although its URL's is not (a sandboxed
    /// frame without `allow-same-origin`). Set by the embedder before the
    /// context services.
    opaque_origin: Cell<bool>,
    /// The origin a sandboxed (opaque-origin) document would have without the sandbox (its
    /// "precursor origin"): what CSP's `'self'` matches in it, as Chrome.
    csp_precursor_origin: RefCell<Option<String>>,
    /// The `Connection-Allowlist` headers of the document shown, with the document they belong
    /// to (another document has none: [`PageDom::connection_allowlist`]).
    connection_allowlist: RefCell<Option<(NodeId, std::sync::Arc<pyro_net::connection_allowlist::ConnectionPolicy>)>>,
    /// The `Integrity-Policy` headers of the document shown, with the document they belong to
    /// ([`PageDom::integrity_policy`]).
    integrity_policy: RefCell<Option<(NodeId, std::sync::Arc<crate::integrity_policy::IntegrityPolicy>)>>,
    /// Schemeful site of this environment's top-level document at creation.
    cookie_partition_key: RefCell<Option<String>>,
    cookie_site_context: Cell<pyro_net::cookies::SiteContext>,
    /// Inherited by dedicated workers from an iframe with cross-origin ancestors.
    notifications_denied_by_ancestors: Cell<bool>,
    /// The document's `Document-Isolation-Policy` (0 none, 1 `isolate-and-require-corp`, 2
    /// `isolate-and-credentialless`), which keys its agent cluster with its origin.
    isolation: Cell<u8>,
    /// The anonymous partition of a credentialless iframe tree this document belongs to
    /// (`crate::credentialless`).
    pub(crate) anonymous: RefCell<Option<crate::credentialless::Anonymous>>,
    /// For a top-level document: the partition its credentialless frames share, made on first use.
    pub(crate) credentialless_root: std::cell::OnceCell<Rc<crate::credentialless::CredentiallessPartition>>,
    /// The document has storage access (Storage Access API): `requestStorageAccess()` was granted
    /// to it, or a same-origin navigation of its own frame kept the previous document's. Its
    /// unpartitioned cookies are then not blocked (`crate::storage_access`).
    pub(crate) storage_access_granted: Cell<bool>,
    agent_cluster: RefCell<AgentCluster>,
    origin_keyed: Cell<bool>,
    /// HTML "sticky activation": the user interacted with the document.
    sticky_activation: Cell<bool>,
    /// Activation that automation granted without any input (a CDP evaluation with `userGesture`,
    /// [`PageDom::notify_user_activation`]). Chrome keeps it out of the DOM: `navigator.userActivation`
    /// does not see it, only the autoplay policy does (`has_sticky_activation`).
    automation_activation: Cell<bool>,
    flushing_iframes: Cell<bool>,
    /// The document's render-blocking element set (see `render_blocking`).
    pub(crate) render_blocking: crate::render_blocking::RenderBlocking,
    connected_iframes: RefCell<FxHashSet<NodeId>>,
    /// URLs of the classic scripts this document fetched CORS-cross-origin (tainting "opaque"):
    /// their errors are muted (HTML "muted errors": "Script error.", no location, no error).
    muted_scripts: RefCell<FxHashSet<String>>,
    /// Synthetic `https://opaque.invalid/pyro-sanitized/<id>` eval URLs mapped back to their real
    /// script URLs so CSP / Trusted Types violation reports still report the real `sourceFile`.
    sanitized_script_urls: RefCell<FxHashMap<String, String>>,
    /// Pre-redirect request URLs for muted cross-origin classic scripts (`final_url -> request_url`),
    /// exposed for LoAF callback `sourceURL` attribution without leaking redirect targets.
    muted_script_pre_redirects: RefCell<FxHashMap<String, String>>,
    /// URLs of the classic scripts this document fetched (muted or not): what a `Profiler` of it may show of a
    /// cross-origin script (`crate::profiler`).
    fetched_scripts: RefCell<FxHashSet<String>>,
    /// Base URLs (query and fragment stripped) of classic and module scripts executed in this document.
    executed_scripts: RefCell<FxHashSet<String>>,
    /// Latest full URLs (preserving query/fragment) of non-muted executed scripts, keyed by bare URL,
    /// because JavaScriptCore strips query/fragment from stack frame `sourceURL`s.
    executed_full_script_urls: RefCell<FxHashMap<String, String>>,
    /// The document's `Document-Policy` allows `js-profiling` (`crate::profiler`).
    js_profiling: Cell<bool>,
    /// HTML "has been revealed": the document's `pagereveal` event fired (`lifecycle::reveal`).
    pub(crate) revealed: Cell<bool>,
    /// Whether the document's cross-document arrival `@navigation` state is active
    /// until both `load` and `pagereveal` have finished.
    crossdoc_nav_active: Cell<bool>,
    /// Whether the document's window `load` event has completed (`lifecycle::load_event`).
    load_complete: Cell<bool>,
    /// The old state of the document this one replaced, when a same-origin navigation started an
    /// outbound view transition: the document's `pagereveal` takes it
    /// (`view_transition::start_inbound`).
    pub(crate) inbound_transition: Cell<Option<crate::view_transition::Outbound>>,
    /// How many windows that keep their opener this document's script has opened (`window.open` with
    /// a popup ticket): a prerender activation compares it before and after `pageswap`'s listeners.
    kept_opener_popups: Cell<u32>,
    /// User-activation flag for an impending cross-page named-popup navigation (`Sec-Fetch-User`).
    next_navigation_user_activated: Cell<Option<bool>>,
    pub(crate) selectors: RefCell<SelectorCache>,
    /// Attribute and tag names by JavaScript string identity (see `names`).
    pub(crate) names: crate::names::NameTable,
    /// Members of live collections by (root, kind), shared by every
    /// collection object over the same root and kind
    /// (`collections::CollectionData`).
    pub(crate) collection_members: RefCell<crate::collections::MemberCache>,
    /// Node references released by finalized wrappers while the DOM was
    /// borrowed; applied at the next safe point.
    pending_release: RefCell<Vec<NodeId>>,
    /// (DOM version, removal count) seen by the last `after_task`.
    after_task_stamp: Cell<Option<(u64, u64)>>,
    /// `(body, background attr)` last flushed for `<body background="...">` layout image discovery.
    flushed_body_bg: RefCell<Option<(NodeId, String)>>,
    /// The document timeline's current time (ms) as this task first read it: it does not
    /// advance within a task (Web Animations: timelines update once per frame), so two reads
    /// in one task agree. Cleared at each task checkpoint.
    timeline_time: Cell<Option<f64>>,
    current_script: Cell<Option<NodeId>>,
    /// The document `current_script` belongs to: the script's node document when it started
    /// (HTML "execute the script element" sets that Document's `currentScript`), which stays
    /// the owner of the setting if the script is moved to another document meanwhile.
    current_script_document: Cell<Option<NodeId>>,
    pub(crate) realms: RefCell<FxHashMap<RealmId, WeakRealm>>,
    /// Incumbent realm (HTML "callback context") captured at `addEventListener` time when it
    /// differs from the target's realm, keyed by `(target, handle)`.
    pub(crate) listener_incumbents: RefCell<FxHashMap<(pyro_dom::events::TargetKey, u64), WeakRealm>>,
    /// Script source location captured when an event listener or handler is registered, for LoAF.
    pub(crate) listener_locations: RefCell<FxHashMap<(pyro_dom::events::TargetKey, u64), crate::perf::script::CallbackLocation>>,
    /// The main-world realm (`main_world_realm`): of `realms`, the earliest
    /// without a world name, kept as realms register (`register_realm`) and
    /// found again among them when it is gone.
    main_world: RefCell<Option<WeakRealm>>,
    pub(crate) url_params_helpers: RefCell<FxHashMap<RealmId, Persistent>>,
    /// The custom element definitions of this page's realms (`crate::custom`).
    pub(crate) custom_elements: RefCell<crate::custom::Registry>,
    pub(crate) header_helpers: RefCell<FxHashMap<RealmId, Persistent>>,
    pub(crate) encoding_helpers: RefCell<FxHashMap<RealmId, Persistent>>,
    /// install.js's `blobParts` conversion, per realm (file.rs).
    pub(crate) blob_parts: RefCell<FxHashMap<RealmId, Persistent>>,
    /// Wrappers kept alive because they hold listeners for a connected
    /// node (or an active non-node target): (realm, target) -> wrapper.
    pub(crate) pinned: RefCell<FxHashMap<(RealmId, TargetKey), Persistent>>,
    /// The wrappers of this page's nodes, by node index: where a node keeps
    /// its wrapper (`pyro_js::WrapperRef`, raw), one per script world, for up
    /// to two worlds (the page's and one isolated world; a third world's
    /// wrappers go through the realm's identity map). Finding a node's
    /// wrapper is a load from here, and how long it lives is its keep flag,
    /// set while the node is in the active document: no identity map, no pin
    /// map and no protected value per wrapper. An entry is removed when the
    /// wrapper's payload is dropped (`NodeData::drop`), which holds a node
    /// reference until then, so an index never names another node.
    node_wrappers: RefCell<Vec<[(u32, usize); 2]>>,
    /// Node wrappers pinned since the last task because script added a property to them, to
    /// unpin if the node is not connected and to mark for re-pinning when it connects.
    pub(crate) new_property_pins: RefCell<Vec<(RealmId, NodeId)>>,
    /// Window event-target keys (document -> window parent in event paths).
    /// (document, Window event-target key) pairs.
    pub(crate) window_keys: RefCell<Vec<(NodeId, TargetKey)>>,
    /// Window event-target keys retained after `detach()` so `document.open()`
    /// on an active-but-not-fully-active document can still clear Window listeners.
    retired_window_keys: RefCell<Vec<(NodeId, TargetKey)>>,
    /// Per-realm plain object holding Window listeners (page realms use the
    /// default JSC global, which cannot carry private properties).
    pub(crate) window_holders: RefCell<FxHashMap<RealmId, Persistent>>,
    /// Rust-side mirror of each realm's Window listener array slots for O(1) lookup.
    pub(crate) window_listeners: RefCell<FxHashMap<RealmId, crate::target::ListenerFns>>,
    /// Per-realm private holder (null-prototype object, next free index)
    /// keeping Window [SameObject] wrappers (navigator, crypto, ...) alive:
    /// the identity map is weak, and script expandos / defineProperty
    /// overrides on them must survive collection.
    pub(crate) same_objects: RefCell<FxHashMap<RealmId, (Persistent, u32)>>,
    /// Event targets of each realm's `visualViewport` and `screen.orientation`
    /// (registered by their wrappers, removed when those are collected), for
    /// the embedder's resize and orientation change events.
    pub(crate) viewport_targets: RefCell<Vec<(crate::window::ViewportTarget, TargetKey)>>,
    /// Live `MediaQueryList` targets with the
    /// last `matches` each reported, for the embedder's `change` events.
    pub(crate) media_queries: RefCell<Vec<crate::layout_api::MediaQueryEntry>>,
    /// Live `ContainerQueryList` targets with the last `matches` each reported.
    pub(crate) container_queries: RefCell<Vec<crate::layout_api::ContainerQueryEntry>>,
    /// Each realm's original `structuredClone` (MessagePort cloning).
    pub(crate) structured_clones: RefCell<FxHashMap<RealmId, Persistent>>,
    /// Each realm's message encoder and decoder for workers, once it has used one.
    pub(crate) worker_wire: RefCell<FxHashMap<RealmId, Persistent>>,
    /// Workers this document started that have not ended (`crate::worker`).
    pub(crate) workers: RefCell<Vec<Rc<crate::worker::WorkerInner>>>,
    /// This document as a service worker client, once it is one.
    pub(crate) sw_client: RefCell<Option<Rc<crate::service_worker::ClientInner>>>,
    /// Monotonic focus sequence updated whenever this document (or a descendant frame) receives focus.
    sw_focus_seq: Cell<u64>,
    /// A service worker controls this document: its requests go there
    /// (`service_worker::route`). The one test uncontrolled requests pay.
    pub(crate) sw_controlled: Cell<bool>,
    /// Counts the changes of this document's service worker controller (`clients.claim()`, an
    /// activation): what a document kept from one controller's time must not outlive.
    pub(crate) sw_controller_epoch: Cell<u32>,
    /// The document is shown in a child frame (a client's `frameType`).
    nested_frame: Cell<bool>,
    window_chrome: Cell<(bool, i32, i32)>,
    script_sizable: Cell<bool>,
    script_closable: Cell<bool>,
    window_closed: Cell<bool>,
    pub(crate) bar_props: Rc<RefCell<[Option<Persistent>; 6]>>,
    /// Base viewport prior to Web Preferences API overrides, and active overrides.
    base_viewport: RefCell<Option<pyro_dom::media::Viewport>>,
    pub(crate) preference_overrides: RefCell<crate::preferences::PreferenceOverrides>,
    /// Each realm's original `Object.defineProperty` ([Replaceable] setters).
    pub(crate) define_properties: RefCell<FxHashMap<RealmId, Persistent>>,
    /// MessagePorts whose peer was collected; their pins are reconciled at
    /// the next `after_task` (recorded from `Drop`, which must not run JS).
    pub(crate) pending_port_reconcile: RefCell<Vec<std::rc::Weak<crate::message_channel::PortInner>>>,
    pub(crate) last_removals: Cell<u64>,
    next_event: Cell<u64>,
    /// HTML "in error reporting mode": an `error` event for an uncaught
    /// exception is being dispatched at the Window, so an exception thrown
    /// by one of its listeners is reported without a second event.
    pub(crate) error_reporting: Cell<bool>,
    /// Error events report_exception fired at a worker's global already: the
    /// worker's later report of the same exception goes only to its owner.
    pub(crate) reported_errors: Cell<u32>,
    /// (event id, realm) while an `error` event for an uncaught exception
    /// is dispatched: as in Chrome, only the listeners of the world that
    /// threw see it (an isolated world's error skips the page's `onerror`,
    /// the page's errors skip the isolated worlds).
    pub(crate) error_event_world: Cell<Option<(u64, RealmId)>>,
    /// The document's clock (`performance.now()`), which `Event.timeStamp`
    /// reads so both share a time origin and a resolution.
    event_clock: RefCell<Option<Rc<dyn Fn(std::time::Instant) -> f64>>>,
    /// Each realm's installer of `isTrusted`, a [LegacyUnforgeable] accessor:
    /// an own property of every event (`event::define_unforgeables`).
    pub(crate) event_unforgeables: RefCell<FxHashMap<RealmId, Persistent>>,
    /// Each realm's property descriptor of `Document.location`, a
    /// [LegacyUnforgeable] accessor: one getter and setter per realm, an own
    /// property of every document (`node::define_document_unforgeables`).
    pub(crate) document_unforgeables: RefCell<FxHashMap<RealmId, Persistent>>,
    /// CSS animation and transition event timelines.
    pub(crate) animation_events: crate::animation_events::State,
    pub net: RefCell<Option<pyro_net::NetClient>>,
    pub(crate) cookie_observers: RefCell<Vec<crate::cookie_store::events::WindowObserver>>,
    pub(crate) dbsc_observers: crate::dbsc_observer::BindingState,
    pub(crate) intersections: crate::intersection_observer::BindingState,
    /// Performance timeline buffers and observer queues of the entry types in `perf/`.
    timeline: crate::perf::timeline::TimelineBuffers,
    pub(crate) resizes: crate::resize_observer::BindingState,
    /// Scroll event targets awaiting the next rendering update, per document
    /// (None: the document itself), each fired once ("pending scroll event
    /// targets"). Keyed by document: a task dropped by a navigation must not
    /// block the next document's events. The value: whether a `scrollend`
    /// follows (a scroll that ran to completion, not a layout clamp).
    pub(crate) pending_scrolls: RefCell<Vec<((NodeId, Option<NodeId>), bool, Rc<()>)>>,
    /// pyro: the offset each scroller (document, None: the viewport) had when its last `scroll`
    /// event fired: a layout adjustment that brings it back there before the next event is no
    /// scroll to report (`layout_api::scroll_back_where_reported`).
    pub(crate) scroll_reported: RefCell<std::collections::HashMap<(NodeId, Option<NodeId>), (i32, i32)>>,
    /// pyro: whether each `content-visibility: auto` element skipped its contents when its
    /// `contentvisibilityautostatechange` last fired (`layout_api::content_visibility_events`).
    pub(crate) cv_auto_states: RefCell<std::collections::HashMap<NodeId, bool>>,
    /// pyro: whether a paced check of those states is queued, and the layout observation stamp
    /// they were last read at (`layout_api::schedule_content_visibility_check`).
    pub(crate) cv_auto_check: Cell<(bool, Option<((u64, u64, u32, u32), u64)>)>,
    /// The DOM version scroll offsets were last re-clamped at, and whether a
    /// re-clamp is queued for the next frame (`layout_api::clamp_scrolls`).
    pub(crate) scroll_clamp: Cell<(Option<u64>, bool)>,
    pub(crate) pending_focus_fixup: Cell<bool>,
    pub(crate) submit_behaviors: RefCell<FxHashMap<NodeId, Rc<crate::internals::SubmitButtonBehaviorState>>>,
    pub(crate) mutations: crate::mutation_observer::BindingState,
    /// `<img>` `currentSrc` between a relevant mutation and the microtask it queues
    /// (`html::current_src_checkpoint`).
    pub(crate) current_src: RefCell<crate::html::CurrentSrcState>,
    pub(crate) identity: RefCell<crate::identity::IdentityState>,
    /// CSP violation reports of the document shown: its `Reporting-Endpoints` and the reports
    /// it sent (`csp_report`).
    pub(crate) csp_reports: RefCell<crate::csp_report::ReportState>,
    /// The browser context's permissions and clipboard.
    context_services: RefCell<Rc<crate::navigator_extras::ContextServices>>,
    /// `navigator.maxTouchPoints` (Emulation.setTouchEmulationEnabled).
    max_touch_points: Cell<u32>,
    /// Per realm with PermissionStatus change listeners: the function that
    /// re-reads their states (navigator_extras).
    pub(crate) permission_watchers: RefCell<Vec<(pyro_js::WeakRealm, pyro_js::Persistent)>>,
    pub(crate) fetch_state: crate::fetch::FetchState,
    pub(crate) xhr_state: crate::xhr::XhrState,
    pub(crate) file_readers: crate::file_reader::ReaderState,
    pub(crate) local_storage: RefCell<crate::storage::StorageNamespace>,
    pub(crate) session_storage: RefCell<crate::storage::StorageNamespace>,
    pub(crate) opaque_storage: crate::storage::OpaqueStorage,
    /// The unpartitioned Web Storage areas this document's `StorageAccessHandle`s handed out:
    /// (session, storage key, area id). A change by another document reaches them as `storage` events.
    pub(crate) storage_handles: RefCell<Vec<(bool, String, u64)>>,
    /// A `StorageAccessHandle` with `createObjectURL` or `revokeObjectURL` was made: the document
    /// resolves the first-party blob URLs of its origin too (`url::SharedBlob::may_resolve`).
    pub(crate) blob_storage_access: Cell<bool>,
    /// Named popups this document opened (`window.open(url, name)`): a
    /// later open with the same name reuses the popup while it is open.
    pub(crate) popups: RefCell<Vec<(String, Rc<crate::popup::PopupState>)>>,
    /// The window's current target name (`window.name`) when updated by script.
    window_name: RefCell<String>,
    /// Whether the clipboard changed while this document was unfocused (`clipboardchange` fires on focus).
    pub(crate) pending_clipboard_change: Cell<bool>,
    /// Document Picture-in-Picture: this document is a Picture-in-Picture window's.
    document_pip: Cell<bool>,
    /// The top-level document this one shares user activation with: a Picture-in-Picture window's opener,
    /// or the Picture-in-Picture window an opener has open ([`PageDom::link_document_pip`]).
    pub(crate) pip_peer: RefCell<std::rc::Weak<PageDom>>,
    /// Messages this document's scripts posted (`postMessage` to any window) whose delivery task
    /// has not run yet: its `load` waits for them, as HTML queues `load` as a task after them.
    pub(crate) outgoing_messages: std::cell::Cell<u32>,
    /// What this document keeps of its `URL.createObjectURL` URLs (the objects are in the
    /// context's blob URL store, `ContextServices::blob_urls`); revocation, document
    /// replacement and disposal drop them.
    pub(crate) blob_urls: RefCell<FxHashMap<String, crate::url::BlobUrlEntry>>,
    /// Snapshot of `blob:` URLs attached to `<link rel=preload|modulepreload|prefetch>` before
    /// `URL.revokeObjectURL` can clear them synchronously in the same JS turn.
    preload_blobs: RefCell<FxHashMap<(NodeId, String), (bytes::Bytes, String)>>,
    /// Snapshot of the document's CSP `PolicyList` at the moment each pending `<img>` update was
    /// initiated (`flush_mutation_events`), before a subsequent `<meta http-equiv="Content-Security-Policy">`
    /// in the same JS turn can change it.
    pending_image_csp: RefCell<FxHashMap<NodeId, (u64, Option<std::sync::Arc<pyro_net::csp::PolicyList>>)>>,
    /// `document.referrer` and the `Referrer-Policy` header of the document's
    /// response, set by the embedder at commit (`crate::fetch`).
    pub(crate) referrer: crate::fetch::DocumentReferrer,
    /// The document response's `Last-Modified` header as Unix milliseconds, set by the
    /// embedder at commit (`document.lastModified`).
    last_modified: std::cell::Cell<Option<f64>>,
    /// Per-document `Last-Modified` timestamps (Unix ms) for non-main documents such as XHR `responseXML`.
    doc_last_modified: RefCell<FxHashMap<NodeId, f64>>,
    /// The committed document response's HTTP status code (`0` for local/opaque responses).
    document_status: std::cell::Cell<u16>,
    pub(crate) reflected_url_base: RefCell<Option<crate::html::ReflectedUrlBase>>,
    hooks: RefCell<Option<Rc<dyn PageHooks>>>,
    ready: RefCell<FxHashMap<NodeId, &'static str>>,
    /// HTML "visibility state" of the document is "hidden": set as it is
    /// unloaded (`lifecycle::unload`).
    hidden: Cell<bool>,
    /// The window the document is in is minimized (`Browser.setWindowBounds`): its visibility state is
    /// "hidden" until the window is restored ([`crate::lifecycle::set_window_hidden`]).
    window_hidden: Cell<bool>,
    /// HTML "prerendering": the document is in a prerendering navigable (a speculation-rules
    /// `prerender` the user has not activated yet). Its visibility state is "hidden" and it has no
    /// focus until [`crate::lifecycle::activate_prerender`].
    prerendering: Cell<bool>,
    /// True when the document response carried `Supports-Loading-Mode: prerender-cross-origin-frames`.
    prerender_cross_origin_frames: Cell<bool>,
    /// `PerformanceNavigationTiming.activationStart` (ms since the time origin): 0 until activation.
    activation_start: Cell<f64>,
    /// HTML "post-prerendering activation steps list": work the document's APIs delayed while it was
    /// prerendering (`PageDom::when_activated`), run in order by activation.
    activation_queue: RefCell<Vec<Box<dyn FnOnce()>>>,
    pub(crate) transition_captures: RefCell<Option<Box<crate::view_transition::Captures>>>,
    pub(crate) transition_quota: RefCell<Option<std::sync::Arc<crate::view_transition::Quota>>>,
    /// The document's unload events (`pagehide` ...) have started: set before the first is
    /// dispatched, so a listener whose actions unload it again (removing an ancestor frame) does
    /// not run them twice.
    unloading: Cell<bool>,
    /// `beforeunload` listeners of this document running now (HTML "unload counter").
    before_unload_depth: Cell<u32>,
    /// HTML "ignore-opens-during-unload counter": incremented while `beforeunload`,
    /// `pagehide`, `visibilitychange` (during unload), or `unload` listeners run.
    ignore_opens_during_unload: Cell<u32>,
    /// `beforeunload` already fired, synchronously, for the script navigation now queued (the
    /// embedder's navigation then does not fire it again).
    before_unload_fired: Cell<bool>,
    /// Navigation Timing of the document, recorded as the lifecycle steps
    /// run (`lifecycle`).
    timing: Cell<DocumentTiming>,
    /// Resource Timing: the document's entry buffer (`resource_timing`).
    pub(crate) resource_timings: crate::resource_timing::ResourceTimings,
    pub(crate) focus_values: RefCell<FxHashMap<NodeId, String>>,
    /// Scoped focusgroup memory: per owner, the item focused last (the
    /// group's tab stop on re-entry unless the owner says `nomemory`).
    pub(crate) focusgroup_memory: RefCell<FxHashMap<NodeId, NodeId>>,
    /// Multi-field keyboard input state for `<input type="date"|"time"|"datetime-local">`.
    pub(crate) multifield_inputs: RefCell<FxHashMap<NodeId, crate::input::MultiFieldState>>,
    /// Typed per-page extension state for decoupled WebAPI subsystems.
    extensions: crate::extensions::ExtensionMap,
    /// Per-page teardown hooks registered by decoupled WebAPI subsystems, run on [`PageDom::dispose`].
    dispose_hooks: RefCell<Vec<Box<dyn FnOnce(&PageDom)>>>,
    /// HTML-in-Canvas: drawable canvases and the `paint` events they owe.
    pub(crate) html_in_canvas: crate::html_in_canvas::Shared,
    /// Presented render snapshot captured immediately before HTML-in-Canvas `onpaint` (`run_paint_step`),
    /// paired with the post-paint `(render_stamp, base_url)` so synchronous invalidations inside
    /// `onpaint` (`elementsFromPoint`) do not affect the current presented frame.
    pub(crate) pre_paint_render: RefCell<Option<(crate::render_snapshot::RenderSnapshot, (u64, u64, u64), String)>>,
    /// Frozen render snapshot captured when a view transition begins rendering suppression.
    pub(crate) suppressed_render: RefCell<Option<crate::render_snapshot::RenderSnapshot>>,
    /// ARIA element reflection (`ariaLabelledByElements`, ...): per element and attribute, the
    /// elements set explicitly and the frozen array last returned (html.rs `AriaRefs`).
    pub(crate) aria_refs: RefCell<FxHashMap<(NodeId, &'static str), crate::html::AriaRefs>>,
    pub(crate) focus_transition: RefCell<Option<FocusTransition>>,
    pub(crate) editing_target: Cell<Option<NodeId>>,
    pub(crate) last_selected_control: Cell<Option<NodeId>>,
    /// Set when an editing host is blurred so the caret is hidden until refocused.
    pub(crate) caret_hidden: Cell<bool>,
    clicking: RefCell<Vec<NodeId>>,
    submitting: RefCell<Vec<NodeId>>,
    hovered: Cell<Option<NodeId>>,
    /// `<img>` resource state set by the embedder: the `src` value the
    /// current load is for, whether it is still loading, and whether the
    /// finished load is decodable (`decode()` resolves).
    pub(crate) images: RefCell<FxHashMap<NodeId, (String, bool, bool)>>,
    /// `<img>` elements whose wrappers must stay kept until a queued `load`/`error` task runs
    /// (e.g. `Source::Invalid` or CSP-blocked images where `images` already has `pending = false`).
    pub(crate) kept_loading_images: RefCell<FxHashSet<NodeId>>,
    /// pyro: HTML's list of available images, by (absolute URL, CORS state: 0 none, 1 anonymous,
    /// 2 use-credentials), oldest first.
    available_images: RefCell<Vec<((String, u8), AvailableImage)>>,
    /// Decoded natural `(width, height)` of CSS images loaded for this document (for Element Timing / LCP).
    css_image_dims: RefCell<FxHashMap<String, (f64, f64)>>,
    css_image_gen: Cell<u64>,
    node_ambient: RefCell<FxHashMap<NodeId, u64>>,
    /// BFCache blocking reasons recorded on this document (e.g. `"parser-aborted"`).
    bfcache_reasons: RefCell<Vec<String>>,
    /// Live open (non-closed/non-closing) WebSocket connections on this document.
    open_websockets: Cell<usize>,
    /// Live open `RTCPeerConnection`s on this document.
    open_rtc: Cell<usize>,
    /// Live (non-ended) `MediaStreamTrack`s on this document.
    live_media_tracks: Cell<usize>,
    /// Whether `navigator.keyboard.lock()` is currently active on this document.
    keyboard_locked: Cell<bool>,
    /// Thread-safe BFCache residency/eviction state shared with BroadcastChannel, WebLocks, etc.
    bfcache_gate: Arc<BfCacheGate>,
    /// Owner BFCache residency state (either this document's own gate, a dedicated worker's creator
    /// gate, or the set of connected document gates for a shared worker).
    bfcache_owner: RefCell<BfCacheOwner>,
    /// Closures (e.g. WebSocket events arriving while parked) deferred until BFCache restore.
    bfcache_deferred: RefCell<Vec<Box<dyn FnOnce()>>>,
    /// `PerformanceNavigationTiming.notRestoredReasons` for this document (set on non-BFCache traversal).
    not_restored_reasons: RefCell<Option<crate::performance::NotRestoredReasons>>,
    /// pyro: SVG `<image>` elements whose last request gave no image, with its URL
    /// ([`PageDom::set_svg_image_broken`]).
    svg_images_broken: RefCell<FxHashMap<NodeId, String>>,
    /// `images` size at which entries of collected elements are dropped.
    images_sweep_at: Cell<usize>,
    /// Pending `HTMLImageElement.decode()` promises (`crate::image_decode`).
    pub(crate) image_decodes: RefCell<FxHashMap<NodeId, Vec<crate::image_decode::PendingDecode>>>,
    /// HTML: the top-level document's "autofocus candidates" (`lifecycle::flush_autofocus_candidates`).
    pub(crate) autofocus_candidates: RefCell<Vec<NodeId>>,
    /// HTML: the top-level document's "autofocus processed flag".
    pub(crate) autofocus_processed: Cell<bool>,
    /// HTML: whether the document has ever resolved a non-null target element for its URL fragment
    /// (removing that element from the DOM does not clear the document's target element for autofocus).
    pub(crate) had_url_target: Cell<bool>,
    /// Encoded bytes of loaded `<img>`s the embedder kept for canvas use
    /// ([`PageDom::set_image_bytes`]), decoded on first use.
    image_bytes: RefCell<FxHashMap<NodeId, ImageBytes>>,
    /// Bytes `image_bytes` holds: (encoded, decoded), kept as entries come
    /// and go.
    image_bytes_kept: Cell<(usize, usize)>,
    /// Loads refused for the encoded budget since `image_bytes` was last
    /// swept for collected elements (a sweep per that many: amortized O(1)).
    image_bytes_refused: Cell<usize>,
    /// Bitmaps of canvas elements with a 2D context (`canvas.rs`), for
    /// painting them.
    /// With the color space each bitmap is in, and its last conversion to sRGB (source rows, held
    /// weakly, and converted rows) for one that is not.
    #[allow(clippy::type_complexity)]
    pub(crate) canvas_surfaces: RefCell<Vec<(NodeId, std::rc::Weak<RefCell<pyro_canvas::Surface>>, pyro_dom::canvas_color::Space, Rc<Cell<bool>>, RefCell<Option<(std::sync::Weak<Vec<u8>>, std::sync::Arc<Vec<u8>>)>>)>>,
    /// Origin-clean flags of registered `<canvas>` 2D contexts (for HTML-in-Canvas privacy).
    pub(crate) canvas_clean_flags: RefCell<FxHashMap<NodeId, Rc<Cell<bool>>>>,
    /// `<canvas>` elements whose WebGL/WebGL2 default framebuffer has been drawn to (for Paint Timing FCP).
    pub(crate) webgl_drawn_canvases: RefCell<FxHashSet<NodeId>>,
    /// WebGL default drawing-buffer bitmaps (`markDrawn`) presented on paint.
    pub(crate) webgl_bitmaps: RefCell<FxHashMap<NodeId, (u32, u32, std::sync::Arc<Vec<u8>>)>>,
    /// Canvas elements whose control went to an `OffscreenCanvas`
    /// (`transferControlToOffscreen`), with the frame it shows there.
    pub(crate) canvas_placeholders: RefCell<Vec<(NodeId, std::sync::Arc<crate::canvas::Placeholder>)>>,
    /// This thread's offscreen contexts drawing for a placeholder: their
    /// frame is committed after each task (`canvas::commit_frames`).
    pub(crate) canvas_commits: RefCell<Vec<crate::canvas::FrameCommit>>,
    /// A 2D context, `OffscreenCanvas` or `createImageBitmap` was used:
    /// image bytes are worth keeping ([`PageDom::wants_image_bytes`]).
    pub(crate) canvas_used: Cell<bool>,
    /// Per-element `image-animation` timeline: `(accumulated_ms, running_since_ms, last_state)`.
    /// `last_state`: `0 = normal/running`, `1 = paused`, `2 = stopped`, `3 = hidden (display: none)`.
    pub(crate) image_anim_state: RefCell<FxHashMap<NodeId, (f64, Option<f64>, u8)>>,
    pub(crate) image_anim_dom_version: Cell<u64>,
    /// HTMLMediaElement state of the elements script or a load touched.
    pub(crate) media: crate::media::MediaElements,
    /// The last mouse input's position and state, for boundary events when
    /// content under a stationary pointer changes.
    pub(crate) pointer: RefCell<Option<crate::input::MouseInput>>,
    /// True when the last recorded `pointer` came from compatibility mouse events of a touch tap
    /// (must not re-hit-test newly inserted elements on deferred hover updates).
    pub(crate) pointer_from_touch: Cell<bool>,
    /// The wheel transaction: the target of the latest wheel input and when it came. Wheel events that follow
    /// within `input::WHEEL_TRANSACTION_TIMEOUT` keep going to it, wherever the pointer is by then.
    pub(crate) wheel_latch: Cell<Option<crate::input::WheelLatch>>,
    /// A deferred hover update after the hovered element was removed is
    /// scheduled (`crate::input::update_hover_after_task`).
    pub(crate) hover_update_queued: Cell<bool>,
    /// `moveBefore` moved a node while a pointer was hovering: refresh `:hover` at the next frame.
    pub(crate) hover_dirty_on_frame: Cell<bool>,
    /// Observation stamp `(document, (obs_stamp), x_bits, y_bits)` at the last hover hit-test.
    pub(crate) hover_check_stamp: Cell<Option<(NodeId, ((u64, u64, u32, u32), u64), u64, u64)>>,
    /// The hovered node's ancestor chain, for boundary events after it was removed.
    pub(crate) hover_trail: RefCell<crate::input::HoverTrail>,
    press_targets: Cell<[Option<NodeId>; 5]>,
    pub(crate) pressed_pseudo: Cell<Option<pyro_dom::geometry::GeneratedHit>>,
    /// Open `<select>` picker just opened on the current left `mousedown`, with press coordinates.
    pub(crate) opened_select_on_down: Cell<Option<(NodeId, f64, f64)>>,
    /// The scrollbar thumb drag in progress ([`crate::scrollbar_drag`]).
    pub(crate) scrollbar_drag: Cell<Option<crate::scrollbar_drag::Drag>>,
    /// The `pointerdown` of the press in progress was canceled: its
    /// compatibility mouse events (moves while down, `mouseup`) are not
    /// sent, as in Chromium; a canceled `pointerup` suppresses nothing.
    pub(crate) compat_mouse_suppressed: Cell<bool>,
    /// Native drag source under a left press that has not moved past the
    /// drag threshold yet, with the press position.
    pub(crate) drag_candidate: Cell<Option<(NodeId, f64, f64)>>,
    /// Native text selection under a primary press (`crate::input`).
    pub(crate) text_drag: Cell<Option<crate::input::TextDrag>>,
    /// Active drag-selection inside a text entry control `(control, anchor_offset)`.
    pub(crate) control_drag: Cell<Option<(NodeId, u32)>>,
    /// The document selection (`crate::editing`), shared by every world.
    pub(crate) selection: RefCell<Option<crate::editing::DocSelection>>,
    pub(crate) selectionchange_pending: RefCell<FxHashSet<NodeId>>,
    /// The custom highlights (`CSS.highlights`, `crate::highlights`), in registration order.
    pub(crate) highlights: RefCell<Vec<crate::highlights::CustomHighlight>>,
    /// The ranges of the last fragment navigation's text directives (`::target-text`).
    pub(crate) target_text: RefCell<Vec<Rc<crate::range::RangeOwner>>>,
    /// The fragment of a cross-document load still to be scrolled to (`crate::highlights`).
    pub(crate) pending_fragment: RefCell<Option<crate::highlights::PendingFragment>>,
    /// The node a text directive scrolled to: where the next Tab starts from when nothing is
    /// focused (HTML "sequential focus navigation starting point").
    pub(crate) sequential_start: Cell<Option<NodeId>>,
    /// Live DOM boundary point left behind when a focused element (or its ancestor) is removed.
    pub(crate) sequential_start_range: RefCell<Option<Rc<pyro_dom::live_range::LiveRange>>>,
    /// Positive `tabindex` of a removed focused element whose removal left `sequential_start`.
    pub(crate) sequential_start_tabindex: Cell<Option<i32>>,
    /// Column sequential focus starting point (`(multicol, column_index)`) set on
    /// activating a `::column::scroll-marker`.
    pub(crate) sequential_start_column: Cell<Option<(NodeId, u32)>>,
    /// Undo/redo steps of user edits (`crate::edit_commands`).
    pub(crate) undo: RefCell<crate::edit_commands::UndoHistory>,
    /// Values set by a formatting command on a collapsed selection.
    pub(crate) typing_values: RefCell<Option<crate::edit_commands::inline_value::TypingValues>>,
    /// The native drag-and-drop session in progress, if any.
    pub(crate) drag: RefCell<Option<crate::input::DragSession>>,
    /// `document.open()`'s script-created parser (`crate::html` document
    /// open/write/close), a close() deferred from a script it runs, and that
    /// script nesting level.
    pub(crate) script_parser: RefCell<Option<pyro_dom::parse::DocumentParser>>,
    pub(crate) script_parser_active: Cell<bool>,
    /// HTML "active parser was aborted" (set when `window.stop()` aborts an active parser;
    /// causes subsequent `document.open()` calls to bail out as a no-op).
    parser_aborted: Cell<bool>,
    pub(crate) script_parser_doc: Cell<Option<NodeId>>,
    pub(crate) script_parser_close: Cell<bool>,
    pub(crate) script_nesting: Cell<u32>,
    /// The eval/Function Trusted Types enforcement last given to the main realm
    /// (`trusted_types::sync_compile_strings`): 0 none, 1 report-only, 2 enforced.
    pub(crate) tt_eval_level: Cell<u8>,
    /// The network parser, lent by the loader while a script it reached runs:
    /// that script's `document.write`s parse at its insertion point.
    pub(crate) network_parser: RefCell<Option<pyro_dom::parse::DocumentParser>>,
    pub(crate) network_parser_lent: Cell<bool>,
    /// External and module scripts reached in written markup, for the embedder
    /// to fetch, and the written parser-blocking one tokenizing waits for.
    pub(crate) written_scripts: RefCell<Vec<NodeId>>,
    pub(crate) written_pending: Cell<Option<NodeId>>,
    /// HTML "ignore-destructive-writes counter": a script that is external or
    /// a module runs, so a write with no insertion point is ignored.
    pub(crate) ignore_destructive_writes: Cell<u32>,
    /// Control activated by a Space keydown, clicked on the matching keyup.
    pub(crate) space_target: Cell<Option<NodeId>>,
    /// Keys typed to search an option of an open picker or a base-appearance listbox by its label, and
    /// the time (ms) of the last: the search restarts after a second (`input::option_typeahead`).
    pub(crate) option_typeahead: RefCell<(Option<NodeId>, String, f64)>,
    /// The last input that can move focus was a pointer press (a key press
    /// clears it): Chrome's `:focus-visible` modality.
    pub(crate) pointer_modality: Cell<bool>,
    /// Set when script `element.focus()` was called and has not yet dispatched a `"focus"` event
    /// (for example on a `display: none` or already-focused element).
    pub(crate) failed_script_focus: Cell<bool>,
    /// Pointer capture of the mouse (pointerId 1), see `crate::input`.
    pub(crate) mouse_capture: Cell<crate::pointer_capture::MouseCapture>,
    /// `<object>` element implicitly capturing a mouse drag while a button is down.
    pub(crate) mouse_object_target: Cell<Option<NodeId>>,
    /// Compatibility mouse boundary already transitioned to this ancestor after a pointer event removed its child.
    pub(crate) compat_mouse_hovered: Cell<Option<NodeId>>,
    /// Active single-touch long-press timer token (incremented to cancel).
    pub(crate) touch_long_press: Cell<u64>,
    /// Set when the current touch sequence already fired a long-press `contextmenu`.
    pub(crate) touch_long_press_fired: Cell<bool>,
    dialog_returns: RefCell<FxHashMap<NodeId, String>>,
    /// Popovers, dialogs and invokers (`popover.rs`).
    pub(crate) popover: crate::popover::PopoverState,
    /// Interest invokers (`interest.rs`): what has interest, and the delays pending.
    pub(crate) interest: RefCell<crate::interest::InterestState>,
    /// Permission elements' state (`permission_element.rs`).
    pub(crate) permission_elements: crate::permission_element::PermissionElements,
    /// `nonce` IDL values, keyed with the content attribute they were set
    /// over: a later attribute change wins, as it updates the internal slot.
    nonces: RefCell<FxHashMap<NodeId, (Option<String>, String)>>,
    pub(crate) sheet_models: RefCell<FxHashMap<NodeId, Rc<crate::css::SheetModel>>>,
    pub(crate) dirty_style_sheets: RefCell<Vec<NodeId>>,
    pub(crate) dirty_constructed_sheets: RefCell<Vec<std::rc::Weak<crate::css::Constructed>>>,
    pub(crate) has_dirty_cssom_sheets: Cell<bool>,
    /// pyro: the `disabled` flag of each node's CURRENT sheet object (its association): one entry
    /// per node, the cell every wrapper of that sheet object shares (`css::sheet_flag`). A detached
    /// sheet object's flag lives only in its wrappers and goes with them.
    pub(crate) sheet_flags: RefCell<FxHashMap<NodeId, (crate::css::SheetGeneration, Rc<Cell<bool>>)>>,
    /// The text of each sheet a `<style>` imported, by its absolute URL (for
    /// `CSSImportRule.styleSheet`); the embedder provides it as it loads.
    /// pyro: by the import's request key (`pyro_dom::cssom::import_key`: its URL and modifiers),
    /// the sheet's URL after redirects and its text.
    /// pyro: and whether the response was CORS-cross-origin (not origin-clean, CSSOM).
    pub(crate) imported_sheets: RefCell<FxHashMap<String, (String, String, bool)>>,
    /// pyro: the response each `<link>`'s style sheet is of: a generation (each response
    /// applied is a new sheet object, CSSOM) and whether it is origin-clean (not
    /// CORS-cross-origin, Fetch tainting "basic"/"cors"). `SheetOwner::rules` checks both.
    pub(crate) sheet_responses: RefCell<FxHashMap<NodeId, SheetResponse>>,
    /// Per-document decoded CSS cache for static stylesheet URLs already fetched cleanly,
    /// allowing synchronous style queries on newly-inserted `<link>` nodes in shadow trees
    /// (matches Blink's per-document stylesheet MemoryCache).
    pub(crate) cached_stylesheets: RefCell<FxHashMap<String, (String, String, Option<String>)>>,
    /// pyro: the URL each `<link>`'s current style sheet was requested at (CSSOM `href` is the
    /// sheet's own location: the link's `href` attribute may name its next sheet already).
    pub(crate) sheet_hrefs: RefCell<FxHashMap<NodeId, String>>,
    /// The constructed sheets each document or shadow root adopts
    /// (`adoptedStyleSheets`), in order; empty unless a script adopted one.
    pub(crate) adopted_sheets: RefCell<FxHashMap<NodeId, Vec<Rc<crate::css::Constructed>>>>,
    pub(crate) import_map_rules: RefCell<crate::css_modules::ImportMapRules>,
    pub(crate) css_module_sheets: RefCell<FxHashMap<String, Rc<crate::css::Constructed>>>,
    pub(crate) pending_css_adopted: RefCell<FxHashMap<String, Vec<(NodeId, Rc<crate::css::Constructed>)>>>,
    pub(crate) pending_adopted_js_sync: RefCell<Vec<NodeId>>,
    /// The CSS-connected font faces of the document as of an author sheets key (`css_font_faces`).
    css_font_faces: RefCell<Option<(pyro_dom::style::AuthorSheetsKey, Rc<Vec<pyro_dom::font_face::CssFace>>)>>,
    css_font_faces_tree_version: Cell<u64>,
    /// pyro: the loaded faces of this realm's `FontFaceSet` (a document's or a worker's) for
    /// canvas text, with a generation that changes with them (font_loading.rs `canvasFaces`).
    canvas_faces: RefCell<(u64, Rc<Vec<pyro_canvas::text::WebFace>>)>,
    /// pyro: the web faces canvas text last drew with, by the key of what made them
    /// (canvas.rs `canvas_web_faces`): their bytes are not copied or decompressed per draw.
    canvas_face_cache: RefCell<Option<(u64, Rc<Vec<pyro_canvas::text::WebFace>>)>>,
    /// pyro: the computed layouts of this document's SVG `<text>` elements, valid for one key (the DOM
    /// version, the viewport and the loaded faces: `svg_text::layout_of`), so repeated `getBBox` /
    /// text queries do not lay the text out again.
    pub(crate) svg_text_cache: RefCell<(u64, FxHashMap<NodeId, Rc<crate::svg_text::TextLayout>>)>,
    /// Tasks queued through [`PageDom::post_task`] so far.
    posted_tasks: Cell<u64>,
    pub(crate) web_tasks: crate::scheduler::PendingTasks,
    /// HTML "completely loaded": the document's `load` and `pageshow` have
    /// been dispatched. Until then a navigation its script starts without a
    /// user gesture replaces its history entry.
    completely_loaded: Cell<bool>,
    /// When trusted input last reached the document (transient activation).
    input_activation: Cell<Option<std::time::Instant>>,
    /// WICG Capability Delegation: transient fullscreen token granted by a `postMessage`.
    delegated_fullscreen: Cell<Option<std::time::Instant>>,
    /// WICG Capability Delegation: transient payment token granted by a `postMessage`.
    delegated_payment: Cell<Option<std::time::Instant>>,
    debugger_gesture: Cell<bool>,
    /// Fullscreen API: the document's fullscreen elements, the topmost last (`crate::fullscreen`).
    pub(crate) fullscreen_stack: RefCell<Vec<NodeId>>,
    /// Per-element `keyboardLock` option for elements on `fullscreen_stack`.
    pub(crate) fullscreen_keyboard_locks: RefCell<Vec<(NodeId, crate::fullscreen::FullscreenKeyboardLock)>>,
    /// Top-level timestamp when Escape was first held down while fullscreen keyboard lock is active.
    pub(crate) fullscreen_escape_down_at: Cell<Option<std::time::Instant>>,
    /// An `exitFullscreen()` task is queued: a further call joins it (`crate::fullscreen::exit`).
    pub(crate) fullscreen_exit_pending: Cell<bool>,
    /// Pointer Lock API: the lock target and the frozen pointer position (`crate::pointer_lock`).
    pub(crate) pointer_lock: RefCell<crate::pointer_lock::State>,
    /// The document's permissions policy (`crate::permissions_policy`): the one source of every
    /// feature gate (fullscreen, compute-pressure, media-playback-while-not-visible, ...).
    pub(crate) permissions_policy: RefCell<crate::permissions_policy::PermissionsPolicy>,
    /// The document's Document Policy (`crate::document_policy`): `Document-Policy` and
    /// `Document-Policy-Report-Only`.
    pub(crate) document_policy: RefCell<crate::document_policy::DocumentPolicyState>,
    /// Elements on `fullscreen_stack` that a descendant document's request pushed (a frame owner made
    /// fullscreen for its content's sake): exiting that content takes them out, a directly requested one stays.
    pub(crate) fullscreen_implicit: RefCell<Vec<NodeId>>,
    /// For a document whose policy does not allow it: whether its frame was rendered at the last
    /// checkpoint (`crate::media::refresh_frame_rendered`).
    pub(crate) media_frame_rendered: Cell<bool>,
    /// An audio context was interrupted (or made interrupted) by a lazy not-rendered check
    /// before a checkpoint pass saw the frame not rendered: the pass owes it a resume once the
    /// frame is rendered again.
    pub(crate) media_audio_blocked: Cell<bool>,
    /// The paint worklet globals (`crate::paint_worklet`: spec requires at least two), made on the first `addModule()`.
    pub(crate) paint_worklet: RefCell<Option<Rc<pyro_js::Realm>>>,
    pub(crate) paint_worklet_second: RefCell<Option<Rc<pyro_js::Realm>>>,
    pub(crate) paint_worklet_defs: RefCell<rustc_hash::FxHashMap<String, crate::paint_worklet::DocumentPaintDef>>,
    /// That worklet's module map (every module of its graphs: entries and imports).
    pub(crate) paint_worklet_modules: pyro_js::WorkletModuleMap,
    /// The animation worklet global (`crate::animation_worklet`), made on the first `addModule()`.
    pub(crate) animation_worklet: RefCell<Option<Rc<pyro_js::Realm>>>,
    /// That worklet's module map (every module of its graphs: entries and imports).
    pub(crate) animation_worklet_modules: pyro_js::WorkletModuleMap,
    /// The layout worklet's own JS Engine (isolated microtask queue) and global (`crate::layout_worklet`).
    pub(crate) layout_worklet_engine: RefCell<Option<pyro_js::Engine>>,
    pub(crate) layout_worklet: RefCell<Option<Rc<pyro_js::Realm>>>,
    /// That worklet's module map (every module of its graphs: entries and imports).
    pub(crate) layout_worklet_modules: pyro_js::WorkletModuleMap,
    /// The AudioWorkletGlobalScopes of this realm's BaseAudioContexts (`crate::audio_worklet`).
    pub(crate) audio_worklets: RefCell<Vec<Rc<crate::audio_worklet::AudioWorkletGlobal>>>,
    /// A range slider being dragged (`crate::input`): the element and its value at the press.
    pub(crate) range_drag: RefCell<Option<(NodeId, String)>>,
    /// An element being resized via its CSS `resize` handle (`crate::input`).
    pub(crate) resize_drag: RefCell<Option<crate::input::ResizeDrag>>,
    /// The window's `load` event is being dispatched (`lifecycle::load`).
    pub(crate) dispatching_load: Cell<bool>,
    /// The identity of the document's origin when it is opaque (the embedder's token, which an
    /// about:blank document shares with its creator); `None`: this document's own.
    opaque_origin_token: Cell<Option<u64>>,
    /// A `blob:` worker's origin is its owner's (HTML "run a worker": the worker's origin is the
    /// script URL's, a blob URL's being its creator's); set for an opaque one, which no URL says.
    origin_key_override: RefCell<Option<String>>,
    /// For a frame (or a worker of one): the id of its top-level document, which stands for the top-level
    /// site in its storage keys when that document has none (`PageDom::storage_top_site`). `None` for a
    /// top-level document.
    pub(crate) storage_top: Cell<Option<u64>>,
    /// A worker of a top-level document: that document's id (the worker is no frame, `storage_top` stays `None`).
    storage_top_root: Cell<Option<u64>>,
    /// HTML "planned navigation" of each form with one, per target (see
    /// [`planned_target`]): the number of its latest submission to it, whose queued task is the
    /// one that navigates.
    planned_navigations: RefCell<Vec<(NodeId, Option<String>, u64)>>,
    /// The document's frame's latest navigation ([`PageDom::navigation_started`]).
    navigation_started: Cell<u64>,
    planned_navigation_seq: Cell<u64>,
    /// HTML "iframe load in progress" (the container's `load` for this document is being fired)
    /// and "mute iframe load" (a `document.open()` during it: the container's next `load` for
    /// this document is not fired, so a load listener that rewrites its frame does not loop).
    iframe_load_in_progress: Cell<bool>,
    mute_iframe_load: Cell<bool>,
    /// The last rejected-promise notification task queued (`event::schedule_rejection_notify`):
    /// its realm, [`PageDom::posted_tasks`] once it was queued, and the list entries it reports.
    pub(crate) rejection_batch: RefCell<Option<(pyro_js::RealmId, u64, Rc<RefCell<Vec<u64>>>)>>,
    /// `FontFace` loads in flight (font_loading.js).
    pub(crate) font_loads: Cell<u32>,
    /// pyro: when the load gate laid the document out (`css_images_delay_load`), once per load.
    load_layout_since: Cell<Option<std::time::Instant>>,
    /// pyro: the DOM version and style generation the load gate last laid the document out at.
    load_layout_version: Cell<(u64, u64)>,
    pub(crate) has_animations_module: Cell<bool>,
    pub(crate) has_view_transition_module: Cell<bool>,
    pub(crate) named_fallback: RefCell<crate::window::NamedFallbackState>,
    /// pyro: when the document was made (its navigation committed): the load gate's safety cap
    /// counts from here.
    created: std::time::Instant,
    /// The font families elements name, as of a DOM version (`used_face_loading`).
    used_font_families: RefCell<Option<(u64, std::collections::HashSet<String>)>>,
    /// Files selected into `<input type=file>` (CDP DOM.setFileInputFiles).
    pub(crate) files: RefCell<FxHashMap<NodeId, Vec<crate::file::FileEntry>>>,
    /// The generation of each file input's selection (`files_changed`): its
    /// `files` returns the same FileList while it stays.
    pub(crate) file_generations: RefCell<FxHashMap<NodeId, u64>>,
    file_generation: Cell<u64>,
    /// Faux layout + style engine of the displayed document. Read it with
    /// [`PageDom::layout`], which first sizes a child frame's viewport.
    pub layout: RefCell<pyro_dom::layout::Layout>,
    /// A child frame's viewport (its iframe's content box): `None` for top
    /// documents, which keep the emulated viewport.
    frame_viewport: RefCell<Option<FrameViewportSource>>,
    image_document_url: RefCell<Option<String>>,
    /// pyro: brings the content sizes of the responsively embedded documents its iframes show up to
    /// date in the DOM store before a script reads its layout (css-sizing-4 `frame-sizing`;
    /// [`PageDom::sync_responsive_frames`]), and whether it is running.
    responsive_frames: RefCell<Option<ResponsiveFramesSource>>,
    responsive_frames_running: Cell<bool>,
    /// Child frames: the viewport was sized from the iframe once (later
    /// changes are resizes), a `resize` task is queued, and the earliest a
    /// listening window re-reads its iframe after a task (with a wake queued).
    frame_sized: Cell<bool>,
    frame_resize_queued: Cell<bool>,
    frame_resize_next: Cell<Option<std::time::Instant>>,
    frame_resize_wake: Cell<bool>,
    /// pyro: the classic scrollbar gutters (horizontal and vertical totals, CSS px) the visual
    /// viewport's size was last read with, and whether they changed since its `resize` fired.
    visual_gutters: Cell<(f64, f64)>,
    visual_resize_due: Cell<bool>,
    /// A task for the visual viewport's due `resize` is queued ([`PageDom::visual_viewport_after_task`]).
    visual_resize_queued: Cell<bool>,
    /// The emulated viewport is `mobile` (a top document): the layout
    /// follows the document's viewport `<meta>` ([`PageDom::layout`]), the
    /// Dom's viewport-`<meta>` version it last took, and the viewport metrics
    /// before a change of it whose `resize` task is queued.
    mobile: Cell<bool>,
    viewport_meta_seen: Cell<Option<u64>>,
    meta_resize_from: Cell<Option<pyro_dom::layout::ViewportMetrics>>,
    this: std::rc::Weak<PageDom>,
}

/// Computes a child frame's viewport from its iframe; `None`: unknown yet,
/// keep the current one.
pub type FrameViewportSource = Rc<dyn Fn() -> Option<pyro_dom::media::Viewport>>;

/// pyro: sets the content sizes of a document's responsively embedded child frames on their
/// iframes (`Dom::set_frame_content_size`), from the browser that knows its frames.
pub type ResponsiveFramesSource = Rc<dyn Fn()>;

/// Navigation Timing marks of a document, in the event clock's
/// milliseconds (`performance.now()`); `None` until the step ran.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DocumentTiming {
    pub dom_interactive: Option<f64>,
    pub dom_content_loaded_start: Option<f64>,
    pub dom_content_loaded_end: Option<f64>,
    pub dom_complete: Option<f64>,
    pub load_start: Option<f64>,
    pub load_end: Option<f64>,
}

/// A media element's resource request (`PageHooks::fetch_media`).
#[derive(Clone)]
pub struct MediaRequest {
    pub url: String,
    /// `<video>` (else `<audio>`): the request's destination.
    pub video: bool,
    /// The element's `crossorigin` attribute.
    pub crossorigin: Option<String>,
    /// How much of the body the element needs.
    pub part: BodyPart,
    /// Called on the page's thread when response headers or body chunks arrive.
    pub on_progress: Option<std::rc::Rc<dyn Fn()>>,
}

impl std::fmt::Debug for MediaRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaRequest")
            .field("url", &self.url)
            .field("video", &self.video)
            .field("crossorigin", &self.crossorigin)
            .field("part", &self.part)
            .finish()
    }
}

/// A fetch that needs only part of a response body (a media element reads
/// container headers): it completes with a prefix and stops the transfer
/// once `enough` or `limit` says so, instead of buffering the whole body
/// (which a live stream never finishes).
#[derive(Clone, Copy, Debug)]
pub struct BodyPart {
    /// Request the body from this offset (`Range: bytes=start-`; 0 sends no
    /// `Range`). A server may ignore it and answer 200 with the whole body.
    pub start: u64,
    /// At most this many body bytes are kept: reaching it completes the
    /// fetch with them.
    pub limit: usize,
    /// Asked at doubling sizes with the body so far and the response's
    /// length (`Content-Length` of an unencoded body, when sent): `true`
    /// completes the fetch with those bytes.
    pub enough: fn(&[u8], Option<u64>) -> bool,
}

impl BodyPart {
    /// The body size `enough` is first asked at; then at each doubling.
    pub const FIRST_CHECK: usize = 16 * 1024;
}

/// A response body cut short by `BodyPart`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partial {
    /// The whole body's length, when the response said.
    pub total: Option<u64>,
}

/// A media resource's response: the body, or the prefix of it that the
/// request's `BodyPart` asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaResponse {
    pub status: u16,
    pub mime: String,
    pub body: Vec<u8>,
    /// `Some`: `body` is a prefix of the response body.
    pub partial: Option<Partial>,
    /// The response may be read back by script (same origin, or CORS):
    /// `drawImage` of the video keeps a canvas origin-clean.
    pub clean: bool,
    /// Fetch: the response's tainting is "opaque" (used to detect mixed opaque/non-opaque ranges).
    pub opaque: bool,
}

/// A fetch-like request from `FontFace` or `XMLHttpRequest` asking to claim a `<link rel=preload>`.
#[derive(Clone, Debug)]
pub struct PreloadClaimRequest {
    pub url: String,
    pub destination: pyro_net::csp::RequestDest,
    pub crossorigin: Option<String>,
    pub credentials: pyro_net::Credentials,
    pub referrer: Option<String>,
    pub referrer_policy: pyro_net::ReferrerPolicy,
    pub integrity: Option<String>,
    pub csp: Option<std::sync::Arc<pyro_net::csp::RequestCsp>>,
}

/// A claimed preload's response payload returned via [`PageHooks::claim_preload_resource`].
#[derive(Clone, Debug)]
pub struct PreloadClaimResponse {
    pub url: String,
    pub status: u16,
    pub mime: String,
    pub charset: Option<String>,
    pub body: Vec<u8>,
    pub cors_same_origin: bool,
    pub opaque: bool,
}

/// A media fetch in flight: dropping it cancels the request.
pub type MediaFetchHandle = Box<dyn std::any::Any>;

/// A navigation requested by the document (link activation, form
/// submission, `location` assignment is pyro-browser's own).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationRequest {
    pub url: String,
    /// Browsing-context name (`target` attribute); None = same frame.
    pub target: Option<String>,
    pub method: String,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<String>,
    /// A new browsing context (popup) keeps its opener (`window.opener`):
    /// `window.open` without `noopener`, or a link or form whose target creates one without
    /// noopener (`window::element_noopener`).
    pub opener: bool,
    /// `window.open`'s returned object watches this popup.
    pub popup: Option<Rc<crate::popup::PopupTicket>>,
    pub window_features: crate::window_features::WindowFeatures,
    /// The request's own referrer policy: a link's `referrerpolicy` state,
    /// no-referrer for `rel=noreferrer` (`None`: the document's policy).
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// The element the navigation comes from (Navigation API
    /// `NavigateEvent.sourceElement`): the followed link, or the submitted
    /// form's submitter (the form itself without one). `None` for a
    /// navigation script started (`window.open`).
    pub source: Option<NodeId>,
    /// A POST form submission's entry list (`NavigateEvent.formData`).
    pub form_entries: Option<crate::formdata::FormEntries>,
    /// The navigation replaces the document's history entry (HTML history
    /// handling "replace"): see [`PageDom::navigates_by_replacing`].
    pub replace: bool,
    /// The navigation is the activation behavior of a trusted click (a followed link, a
    /// submitted form): `NavigateEvent.userInitiated`.
    pub user_initiated: bool,
    /// Creator document's base URL when the initiator (`window.open` entry realm)
    /// differs from the page dispatching the request (e.g. `iframe[srcdoc]` calling `window.top.open`).
    pub creator_base_url: Option<String>,
}

/// The navigable a form submission plans to navigate, for [`PageDom::plan_form_navigation`]:
/// `None` for the form's own frame (no target, an empty one or `_self`), else the keyword
/// (lowercased: `_top`, `_parent`, `_blank`) or the frame name.
fn planned_target(target: Option<&str>) -> Option<String> {
    match target {
        None | Some("") => None,
        Some(t) if t.eq_ignore_ascii_case("_self") => None,
        Some(t) if t.starts_with('_') && matches!(t.to_ascii_lowercase().as_str(), "_top" | "_parent" | "_blank") => {
            Some(t.to_ascii_lowercase())
        }
        Some(t) => Some(t.to_owned()),
    }
}

/// Whether `url` parses as a `javascript:` URL (HTML "navigate to a javascript: URL").
pub fn is_javascript_url(url: &str) -> bool {
    pyro_net::Url::parse(url).is_ok_and(|url| url.scheme() == "javascript")
}

/// How a blocking `alert`/`confirm`/`prompt` was answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DialogAnswer {
    pub accept: bool,
    /// The text a `prompt` returns when accepted (empty when not given).
    pub prompt_text: String,
}

/// HTML "download the hyperlink" for a `download` link.
#[derive(Clone, Debug)]
pub struct DownloadRequest {
    pub url: String,
    /// The `download` attribute value (may be empty).
    pub filename: String,
    /// `blob:`/`data:` bytes and MIME type, captured at activation: the page
    /// may revoke a blob URL right after `click()`. None for HTTP(S) URLs,
    /// which the embedder fetches.
    pub data: Option<(bytes::Bytes, String)>,
    /// The link (`<a>` or `<area>`) that was activated: the Navigation API's `navigate` event for the
    /// download names it as `sourceElement`.
    pub source: Option<NodeId>,
    /// The activation was a trusted click (`NavigateEvent.userInitiated`).
    pub user_initiated: bool,
}

/// Thread-safe gate tracking whether a document (and its workers) is currently parked in BFCache,
/// and whether an external event (Web Locks contention, BroadcastChannel message, OPFS handle, IDB
/// `versionchange`, Clear-Site-Data, Service Worker) has evicted it.
pub struct BfCacheGate {
    in_bfcache: AtomicBool,
    evicted: AtomicBool,
    eviction_reason: Mutex<Option<String>>,
    deferred: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl Default for BfCacheGate {
    fn default() -> Self {
        Self {
            in_bfcache: AtomicBool::new(false),
            evicted: AtomicBool::new(false),
            eviction_reason: Mutex::new(None),
            deferred: Mutex::new(Vec::new()),
        }
    }
}

impl BfCacheGate {
    pub fn enter(&self) {
        self.in_bfcache.store(true, Ordering::Release);
    }

    pub fn exit(&self) {
        self.in_bfcache.store(false, Ordering::Release);
    }

    pub fn is_in_bfcache(&self) -> bool {
        self.in_bfcache.load(Ordering::Acquire)
    }

    /// Queues a cross-thread task if the document is currently parked in BFCache.
    /// Returns `Err(task)` if the document is no longer in BFCache so the caller can run it immediately.
    pub fn defer_if_bfcached(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>> {
        if !self.is_in_bfcache() {
            return Err(task);
        }
        let mut queue = self.deferred.lock().unwrap();
        if !self.is_in_bfcache() {
            return Err(task);
        }
        queue.push(task);
        Ok(())
    }

    pub fn take_deferred(&self) -> Vec<Box<dyn FnOnce() + Send>> {
        std::mem::take(&mut *self.deferred.lock().unwrap())
    }

    /// Marks the parked entry evicted if it is currently in BFCache; returns `true` if evicted.
    pub fn evict_if_bfcached(&self, reason: &str) -> bool {
        if !self.is_in_bfcache() {
            return false;
        }
        let mut slot = self.eviction_reason.lock().unwrap();
        if slot.is_none() {
            *slot = Some(reason.to_owned());
        }
        self.evicted.store(true, Ordering::Release);
        true
    }

    pub fn is_evicted(&self) -> bool {
        self.evicted.load(Ordering::Acquire)
    }

    pub fn eviction_reason(&self) -> Option<String> {
        self.eviction_reason.lock().unwrap().clone()
    }
}

/// Thread-safe handle to the BFCache residency state of the document(s) keeping a context alive.
#[derive(Clone, Default)]
pub enum BfCacheOwner {
    #[default]
    None,
    Single(Arc<BfCacheGate>),
    Shared(Arc<Mutex<Vec<std::sync::Weak<BfCacheGate>>>>),
}

impl BfCacheOwner {
    pub fn is_in_bfcache(&self) -> bool {
        match self {
            Self::None => false,
            Self::Single(g) => g.is_in_bfcache(),
            Self::Shared(list) => {
                let mut guard = list.lock().unwrap();
                let mut live = Vec::with_capacity(guard.len());
                guard.retain(|w| match w.upgrade() {
                    Some(g) => {
                        live.push(g);
                        true
                    }
                    None => false,
                });
                !live.is_empty() && live.iter().all(|g| g.is_in_bfcache())
            }
        }
    }

    pub fn evict_if_bfcached(&self, reason: &str) -> bool {
        match self {
            Self::None => false,
            Self::Single(g) => g.evict_if_bfcached(reason),
            Self::Shared(list) => {
                let mut guard = list.lock().unwrap();
                let mut live = Vec::with_capacity(guard.len());
                guard.retain(|w| match w.upgrade() {
                    Some(g) => {
                        live.push(g);
                        true
                    }
                    None => false,
                });
                if live.is_empty() || !live.iter().all(|g| g.is_in_bfcache()) {
                    return false;
                }
                for g in live {
                    g.evict_if_bfcached(reason);
                }
                true
            }
        }
    }

    pub fn defer_if_bfcached(&self, task: Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>> {
        match self {
            Self::Single(g) => g.defer_if_bfcached(task),
            _ => Err(task),
        }
    }
}

/// Posts a `Send` closure to run on the browser thread as a separate task.
pub type RemotePoster = std::sync::Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

/// Cancellation shared by native focus steps and the browsing-context owner.
/// A nested transition cancels the interrupted one across document boundaries.
#[derive(Clone, Debug)]
pub struct FocusTransition {
    current: Rc<Cell<bool>>,
    prevent_scroll: bool,
}

impl Default for FocusTransition {
    fn default() -> Self {
        Self::new()
    }
}
impl FocusTransition {
    pub fn new() -> Self {
        Self::with_prevent_scroll(false)
    }
    pub(crate) fn with_prevent_scroll(prevent_scroll: bool) -> Self {
        Self { current: Rc::new(Cell::new(true)), prevent_scroll }
    }
    pub(crate) fn prevents_scroll(&self) -> bool {
        self.prevent_scroll
    }
    pub fn is_current(&self) -> bool {
        self.current.get()
    }
    pub fn cancel(&self) {
        self.current.set(false);
    }
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.current, &other.current)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Element(NodeId),
    Window,
    Blur(NodeId),
}

/// Where a document is shown ([`PageHooks::container`]).
pub enum FrameContainer {
    /// The document of a top-level browsing context.
    Top,
    /// A child frame's document: the parent document and the frame's owner
    /// element in it.
    Frame(Rc<PageDom>, NodeId),
    /// Not shown in a page any more (its frame was removed or navigated).
    Detached,
}

/// Embedder (pyro-browser) services the bindings need.
pub type StreamScriptJob = Box<dyn FnOnce(Box<dyn FnOnce()>)>;
pub type StreamScriptReady = Box<dyn FnOnce(StreamScriptJob)>;

/// Window attribution of a `PerformanceScriptTiming` entry relative to the observing document.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ScriptWindowRelation {
    #[default]
    SelfWindow,
    Descendant,
    Ancestor,
    SamePage,
    Other,
}

impl ScriptWindowRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SelfWindow => "self",
            Self::Descendant => "descendant",
            Self::Ancestor => "ancestor",
            Self::SamePage => "same-page",
            Self::Other => "other",
        }
    }
}

pub trait PageHooks {
    /// Where the document is shown: geometry across frames (an
    /// IntersectionObserver's implicit root is the top-level document's
    /// viewport) walks up through it.
    fn container(&self) -> FrameContainer {
        FrameContainer::Top
    }
    /// Observation-only (no JS): the frame that showed this document was
    /// removed from its page (its iframe left the document). Such a document
    /// is no longer fully active although script of it may still be running.
    fn frame_detached(&self) -> bool {
        false
    }
    /// A dedicated or shared worker's global whose "closing" flag is set (`close()` ran in it, or the owner
    /// terminated it): the document-less counterpart of `frame_detached` for what must stop once it is set.
    fn worker_closing(&self) -> bool {
        false
    }
    /// HTML "activation notification": the documents an activation of this one activates too,
    /// besides itself: its ancestors' and its same-origin descendants' (in the frame tree).
    fn activation_peers(&self) -> Vec<Rc<PageDom>> {
        Vec::new()
    }
    /// HTML "consume user activation": every other document of this document's top-level frame
    /// tree, whose transient activation is consumed with this one's.
    fn frame_tree(&self) -> Vec<Rc<PageDom>> {
        Vec::new()
    }
    /// Every other live document in this document's browsing context group (same top-level
    /// frame tree, opener chain, and open popups), for cross-frame/popup target-name lookup.
    fn browsing_context_group_pages(&self) -> Vec<Rc<PageDom>> {
        self.frame_tree()
    }
    /// Same-origin attached ancestor documents in this document's frame tree (nearest first).
    fn same_origin_ancestors(&self) -> Vec<Rc<PageDom>> {
        Vec::new()
    }
    /// `PageDom::id()` of the attached document owning `realm` in this browsing context group.
    fn page_id_for_realm(&self, _realm: pyro_js::RealmId) -> Option<u64> {
        None
    }
    /// Relationship of `source_page_id` to this document for `PerformanceScriptTiming.windowAttribution`.
    fn script_window_relation(&self, _source_page_id: u64) -> ScriptWindowRelation {
        ScriptWindowRelation::Other
    }
    /// Returns the `Window` object of attached same-origin `target_page_id`, or `None` once detached.
    fn script_window_object<'s>(
        &self,
        _scope: &pyro_js::Scope<'s>,
        _target_page_id: u64,
    ) -> Option<pyro_js::Value<'s>> {
        None
    }
    /// The serialized origin of the top-level document of this document's frame tree (the
    /// embedding origin of the Storage Access API); `None` when the embedder cannot tell.
    fn top_level_origin(&self) -> Option<String> {
        None
    }
    /// HTML-in-Canvas: gives the render snapshot of the top document the documents its frames show
    /// now (each frame's markup, URL, sheets and scroll position), as a screenshot does before it
    /// takes one: `drawElementImage` paints an element holding a frame (an `<iframe>`, `<object>`
    /// or `<embed>` showing a document) from it. Called before the DOM is borrowed. Only the
    /// frames the elements `owners` (the frame elements in the drawn subtree) hold, and the frames
    /// in them, of this document's origin are rendered: a frame of another origin is not painted
    /// (HTML-in-Canvas privacy), and rendering it would show how long it takes to a page.
    fn refresh_frame_documents(&self, _owners: &[NodeId]) {}
    /// Fetches a CSS module script URL for declarative `shadowrootadoptedstylesheets`.
    fn fetch_css_module(&self, _url: &str) {}
    /// View Transitions: refreshes all descendant frame documents (including cross-origin ones)
    /// before capturing a document's old transition state, returning any active child-frame
    /// transition frames so they are painted into the parent's old snapshot.
    fn refresh_transition_frame_documents(&self) -> Vec<pyro_dom::geometry::TransitionFrame> {
        Vec::new()
    }
    /// HTML "secure context" for this document, ancestors included (the embedder knows the frame
    /// chain); `None` when it cannot tell (the document's own URL decides then).
    fn is_secure_context(&self) -> Option<bool> {
        None
    }
    /// Mixed Content § 4.3 for a document of an opaque origin (a `data:` frame): whether any of
    /// its ancestor documents has a potentially trustworthy origin, as Chrome walks the frames
    /// (a `data:` frame in an `https:` frame is mixed-content-restricted although the top page
    /// is `http:`, which makes the chain no secure context); `None` when it cannot tell.
    fn embedder_trustworthy(&self) -> Option<bool> {
        None
    }
    /// Observation-only (no JS): this document still belongs to a live owner
    /// frame/loader. Unlike is_focused, unselected frames also return true.
    /// Checked before a request can cancel a shared transition token.
    fn focus_document_is_live(&self) -> bool {
        true
    }
    /// Called outside binding borrows, including same-local-target requests.
    /// False means the owner handled or rejected the request. Owners applying
    /// native helpers must pass this same token and check it after callbacks.
    fn request_focus(&self, _target: FocusTarget, _transition: &FocusTransition) -> bool {
        true
    }
    /// Sequential focus navigation stepped onto a container element (`owner`); attempts to move
    /// focus into its child document's first/last focusable area.
    fn focus_child_frame(&self, _owner: NodeId, _backward: bool) -> bool {
        false
    }
    /// Sequential focus navigation hit the boundary of this child document; continues from its
    /// container element in the parent document.
    fn exit_frame_focus(&self, _backward: bool) -> bool {
        false
    }
    /// Whether this live document is the owner's selected keyboard frame.
    fn is_focused(&self) -> bool {
        true
    }
    /// HTML "ancestor origins list" of this document (`location.ancestorOrigins`, `WindowClient.ancestorOrigins`).
    fn ancestor_origins(&self) -> Vec<String> {
        Vec::new()
    }
    /// Whether this top-level browsing context currently has system/window focus
    /// (HTML `document.hasFocus()`).
    fn window_has_focus(&self) -> bool {
        true
    }

    /// Schedules `task` on the page's event loop as a separate task.
    fn post_task(&self, task: Box<dyn FnOnce()>);
    /// Admit a prioritized web task onto the window or worker's event loop.
    fn post_web_task(
        &self,
        _priority: pyro_runtime::WebPrioritySource,
        _delay: std::time::Duration,
        _task: Box<dyn FnOnce()>,
    ) -> Option<Box<dyn FnOnce()>> {
        None
    }
    /// Queue a `scheduler.yield()` continuation, which outranks tasks of its
    /// priority on the window or worker's event loop.
    fn post_web_continuation(
        &self,
        _priority: pyro_runtime::WebPrioritySource,
        _task: Box<dyn FnOnce()>,
    ) -> Option<Box<dyn FnOnce()>> {
        None
    }
    /// Schedules `task` as a separate task after `delay` (default: at once).
    fn post_delayed_task(&self, _delay: std::time::Duration, task: Box<dyn FnOnce()>) {
        self.post_task(task)
    }
    /// Scrolls this frame's container element (e.g. `<iframe>`) into view in its parent document,
    /// recursively up ancestor frames (HTML "scroll to the fragment").
    fn scroll_frame_into_view(&self) {}
    /// Concrete `(x, y, width, height)` in CSS px relative to the owner element's content box when
    /// this frame is an `<object>`/`<embed>` SVG subdocument sized by `object-fit` /
    /// `object-position`. `None` for normal frames.
    fn frame_viewport_placement(&self) -> Option<(f64, f64, f64, f64)> {
        None
    }
    /// Fetches a media element's resource. `done` runs as a later task on
    /// the owner thread, without binding borrows. Dropping the returned
    /// handle cancels the request (`done` may then never run).
    fn fetch_media(
        &self,
        _request: MediaRequest,
        done: Box<dyn FnOnce(Result<MediaResponse, String>)>,
    ) -> Option<MediaFetchHandle> {
        self.post_task(Box::new(move || done(Err("no media loader".into()))));
        None
    }
    /// Fetch a text track with its media parent's CORS setting. The same
    /// cancellation and document-liveness contract as fetch_media applies.
    fn fetch_text_track(
        &self,
        _url: String,
        _crossorigin: Option<String>,
        done: Box<dyn FnOnce(Result<MediaResponse, String>)>,
    ) -> Option<MediaFetchHandle> {
        self.post_task(Box::new(move || done(Err("no text track loader".into()))));
        None
    }
    /// A media playback timer: runs `task` after `delay` unless cleared
    /// with the returned id. It does not keep the event loop busy.
    fn set_media_timer(&self, delay: std::time::Duration, task: Box<dyn FnOnce()>) -> Option<u64> {
        self.post_delayed_task(delay, task);
        None
    }
    fn clear_media_timer(&self, _id: u64) {}
    /// The document's media elements stopped delaying its load event
    /// (`PageDom::media_delays_load` turned false): check it again.
    fn media_load_delay_released(&self) {}
    /// Attempts to claim a matching `<link rel=preload>` resource for `FontFace` or `XMLHttpRequest`.
    /// Returns `true` when `done` will be invoked asynchronously with `Some(Ok/Err)` (claimed) or
    /// `None` (no matching preload); returns `false` when claiming is unsupported synchronously.
    fn claim_preload_resource(
        &self,
        _request: PreloadClaimRequest,
        done: Box<dyn FnOnce(Option<Result<PreloadClaimResponse, String>>)>,
    ) -> bool {
        let _ = done;
        false
    }
    /// Runs an animation frame of the document soon (its
    /// `requestVideoFrameCallback` callbacks run with it,
    /// [`crate::media::run_video_frame_callbacks`]).
    fn request_animation_frame(&self) {}
    /// Whether an animation frame callback of the document waits for its next frame.
    fn animation_frame_pending(&self) -> bool {
        false
    }
    /// Runs a rendering update of the document soon, for the entry types of
    /// `perf/` (`perf::timeline::request_rendering`): a plain frame timer, not
    /// one of the client-activity eager frames. Defaults to a frame.
    fn request_rendering_frame(&self) {
        self.request_animation_frame();
    }
    /// Starts a navigation of the frame showing the document.
    fn navigate(&self, request: NavigationRequest);
    /// HTML "plan to navigate" (a submitted form): the navigation `navigate`
    /// would start, from one task queued now in the order of the frame's
    /// other navigations, and only if `proceed()` says so when that task
    /// runs (before the `navigate` event). An embedder without such a queue
    /// returns the request: the page then calls `navigate` from a task.
    fn navigate_planned(&self, request: NavigationRequest, _proceed: Rc<dyn Fn() -> bool>) -> Option<NavigationRequest> {
        Some(request)
    }
    /// The document's `window.open` result asked something of its popup,
    /// after (and in order with) the navigation that requested the popup.
    fn popup_command(&self, _popup: Rc<crate::popup::PopupState>, _command: crate::popup::PopupCommand) {}
    /// `window.close()`: the embedder closes the page if its top-level
    /// browsing context is script-closable (a popup). The default ignores it.
    fn close_window(&self) {}
    /// `window.resizeTo()`/`resizeBy()` of a popup: the embedder gives its viewport this size (CSS
    /// pixels) and the window a `resize` event. The default ignores it.
    fn resize_window(&self, _width: u32, _height: u32) {}
    /// The hovered element changed: `link` is the `<a>`/`<area>` with an `href` that is it or
    /// its nearest flat-tree ancestor (`None`: the pointer is over no link). Speculation rules'
    /// `moderate` and `eager` eagerness start on a hovered link. Runs inside the pointer event's
    /// dispatch: it must not run script or borrow the DOM.
    fn link_hover(&self, _link: Option<NodeId>) {}
    /// Whether [`PageHooks::link_hover`] and [`PageHooks::link_pointer_down`] matter now (the document
    /// has speculation rule sets that wait for a pointer): when false the page does not even look for
    /// the link under the pointer.
    fn wants_link_hover(&self) -> bool {
        false
    }
    /// A mouse button or touch went down on `link` (as [`PageHooks::link_hover`] names it), before
    /// `pointerdown` is dispatched. Speculation rules' `conservative` eagerness starts on it, even
    /// when the page cancels the event.
    fn link_pointer_down(&self, _link: NodeId) {}
    /// Thread-safe poster that runs a closure as a task on the page's
    /// browser thread (pyro-net sinks run on the I/O thread). `None` when the
    /// embedder cannot post across threads (network APIs then fail).
    fn remote_poster(&self) -> Option<RemotePoster> {
        None
    }
    /// As `remote_poster`, but not tied to this document: its tasks still run
    /// after the frame navigated or the page closed (while the browser thread
    /// lives). For what outlives the document, such as service worker versions,
    /// whose tasks find their state by id and drop themselves when it is gone.
    fn thread_poster(&self) -> Option<RemotePoster> {
        self.remote_poster()
    }
    /// Transport progress made visible by fetch/XHR on the owner thread.
    /// Called after the delivery snapshot and before any resulting JS, with
    /// binding locks/borrows released. Default embedders need no observer.
    fn network_delivery(&self, _id: pyro_net::RequestId, _frontier: pyro_net::NetworkDelivery) {}
    /// A dedicated worker of this document started or ended.
    fn worker_event(&self, _event: crate::worker::WorkerEvent) {}
    /// A hyperlink download. The default embedder performs none.
    fn download(&self, _request: DownloadRequest) {}
    /// An `<input type=file>` was activated: the embedder may report a file
    /// chooser (CDP Page.fileChooserOpened). There is no native picker.
    fn file_chooser(&self, _input: NodeId, _multiple: bool) {}
    /// `alert`, `confirm` or `prompt` (`kind`) was called from the document
    /// at `url`. An embedder that shows the dialog blocks here until it is
    /// answered and returns the answer; `None` reports it without blocking
    /// (the call then returns what a dismissed dialog gives).
    fn javascript_dialog(
        &self,
        _kind: &'static str,
        _message: String,
        _default_prompt: Option<String>,
        _url: String,
    ) -> Option<DialogAnswer> {
        None
    }
    /// `document.open()` replaced the frame's document's content: the frame
    /// is loading again, so DOMContentLoaded/load can be reported anew, and
    /// the document is no longer the initial about:blank one.
    fn document_reopened(&self) {}
    /// `window.stop()`: HTML "stop loading" the frame. Its ongoing
    /// navigation is canceled and its document aborted: the parser stops and
    /// neither DOMContentLoaded nor load fires (the caller sets readyState).
    fn stop_loading(&self) {}
    /// `document.close()` finished the script-created parser (readyState is
    /// already "interactive"): fire DOMContentLoaded, then load once nothing
    /// blocks it. Returns false when the embedder does not handle it.
    fn document_closed(&self) -> bool {
        false
    }
    /// An external or module script was reached in markup written to a
    /// script-created parser: schedule `PageDom::take_written_scripts` for the
    /// loader (a blocking one reports through
    /// `lifecycle::written_script_fetched`). False when the embedder cannot
    /// load scripts; the write then reports them as unsupported.
    fn streamed_script(&self, _node: NodeId, _live: Rc<dyn Fn() -> bool>, ready: StreamScriptReady) { ready(Box::new(|done| done())); }
    fn written_script_queued(&self) -> bool {
        false
    }
    /// Called without DOM/hook borrows before the inserting native call returns.
    fn iframe_connected(&self, _iframe: NodeId) {}
    /// HTML "prepare the script element" for a connected `<script>` the
    /// parser did not insert: it was inserted, had a child inserted, or got a
    /// `src`. Called like `iframe_connected`, in post-connection order with
    /// it, so an inline classic script can execute before the inserting DOM
    /// call returns. The script's own DOM calls flush their post-connection
    /// steps: see `pyro_js::Realm::reenter_native_callback_hook`.
    fn script_connected(&self, _script: NodeId) {}
    /// Removed iframe owners, descendants before ancestors.
    fn iframe_disconnected(&self, _iframe: NodeId) {}
    fn object_disconnected(&self, _object: NodeId) {}
    fn iframe_attribute_changed(&self, _iframe: NodeId, _attribute: IframeAttribute) {}
    /// Actual child document wrapper, bound to the child's PageDom/world.
    /// `Some(null)` denies access; `None` opts into the legacy NodeId fallback.
    fn frame_document_value<'s>(
        &self,
        _scope: &pyro_js::Scope<'s>,
        _iframe: NodeId,
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        Ok(None)
    }
    /// Live realms of `scope`'s script world in the other documents that share
    /// this page's `Dom`, so a node or event keeps one wrapper across them.
    fn sibling_realms(&self, _scope: &pyro_js::Scope<'_>) -> Vec<pyro_js::Realm> {
        Vec::new()
    }
    /// Legacy document lookup for embedders sharing the parent's binding state.
    fn frame_document(&self, _iframe: NodeId) -> Option<NodeId> {
        None
    }
    fn frame_page_dom(&self, _iframe: NodeId) -> Option<Rc<PageDom>> {
        None
    }
    /// Container `<iframe>`/`<frame>` `marginwidth`/`marginheight` pixel lengths (HTML § 15.3.1).
    fn frame_margins(&self) -> (Option<f32>, Option<f32>) {
        (None, None)
    }
    /// Whether the container `<iframe>`/`<frame>` has `scrolling="no"`.
    fn frame_scrolling_disabled(&self) -> bool {
        false
    }
    /// HTML § 6.6.6 "flush autofocus candidates": whether every ancestor navigable up to the
    /// top-level traversable is same-origin with this document.
    fn autofocus_same_origin_ancestors(&self) -> bool {
        true
    }
    /// This document's `window.opener` as the window running in `scope` sees it (null without
    /// one): the `source` of a message its opener posts through `window.open`'s result.
    fn opener_window<'s>(&self, scope: &pyro_js::Scope<'s>) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        Ok(scope.null())
    }
    /// The creator/opener document's `PageDom` for an auxiliary browsing context, if any.
    fn opener_page(&self) -> Option<Rc<PageDom>> {
        None
    }
    /// Whether this top-level browsing context is an auxiliary one (opened by `window.open`).
    fn is_auxiliary_browsing_context(&self) -> bool {
        false
    }
    /// Whether a popup this document creates must have no opener (HTML "obtain a browsing context
    /// to use for a navigation response", Cross-Origin-Opener-Policy): the document is a frame
    /// whose origin differs from its top-level document's, whose COOP is `same-origin` (or
    /// `same-origin-plus-COEP`).
    fn coop_forces_noopener(&self) -> bool {
        false
    }
    /// COOP access reporting (HTML "cross-origin opener policy access reporting"): the script
    /// of this document, running in `scope`'s realm, reached `property` (a CrossOriginProperties
    /// name, `indexed` or `named`) of the window of document `target`, which is another window
    /// (`target_side`: its `coop_side()`). `called`: a method of the window's class was called
    /// (the engine's source position is then the call's `(`, not the property's `.`).
    /// Called only while some document names a COOP reporting endpoint ([`crate::popup::note_window_access`]).
    fn coop_access(
        &self,
        _scope: &pyro_js::Scope<'_>,
        _target: &Rc<PageDom>,
        _target_side: &dyn std::any::Any,
        _property: &str,
        _called: bool,
    ) {
    }
    /// What `coop_access` of another document needs to know of this one as the accessed window:
    /// an embedder-defined value (`None`: it has none, nothing is reported).
    fn coop_side(&self) -> Option<Rc<dyn std::any::Any>> {
        None
    }
    /// The COOP response a navigation to `about:blank` initiated by this document inherits
    /// (boxed `CoopResponse`, `None` when no embedder).
    fn blank_navigation_coop(&self) -> Option<Box<dyn std::any::Any>> {
        None
    }
    /// WindowProxy of the child browsing context in `scope`'s realm.
    fn frame_window<'s>(&self, _scope: &pyro_js::Scope<'s>, _iframe: NodeId) -> Option<pyro_js::Value<'s>> {
        None
    }
    /// HTML "document-tree child navigable target name property set" lookup for `name`:
    /// `Some(Some(window))` if the first document-tree child navigable with target name `name` is
    /// same-origin, `Some(None)` if it is cross-origin (shadowing any later same-origin child),
    /// `None` if no document-tree child navigable has target name `name`.
    fn named_child_window<'s>(&self, _scope: &pyro_js::Scope<'s>, _name: &str) -> Option<Option<pyro_js::Value<'s>>> {
        None
    }
    /// Whether any document-tree child navigable has target name hashing to `hash`.
    fn named_child_may_exist(&self, _hash: u64) -> bool {
        false
    }
    /// A child window of this top-level page by index (`"0"`) or by
    /// document-tree child navigable target name, as the window running in
    /// `scope`, of another page (a popup's opener), sees it: the child's
    /// global when the two are same origin, else a cross-origin window.
    /// `None` when there is no such child.
    fn foreign_child_window<'s>(
        &self,
        _scope: &pyro_js::Scope<'s>,
        _key: &str,
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        Ok(None)
    }
    /// HTML "the rules for choosing a navigable" for an existing navigable: the WindowProxy, as
    /// `scope` sees it, of the frame of this page that `name` chooses (`_parent`, `_top`, or a
    /// frame's target name). `None` when no frame of the page has that name (a popup, or a new
    /// window, is the caller's to find or make).
    fn target_window<'s>(&self, _scope: &pyro_js::Scope<'s>, _name: &str) -> Option<pyro_js::Value<'s>> {
        None
    }
}

impl PageDom {
    pub fn new(dom: DomRef, document: NodeId) -> Rc<PageDom> {
        dom.borrow_mut().watch_iframes(document).expect("page document");
        dom.borrow_mut().set_document_scripting(document, true).expect("page document");
        // Standalone PageDom embedders create a top-level document. The frame
        // and worker embedders supply the actual inherited storage site below.
        let cookie_partition_key = dom.borrow().document_data(document).ok()
            .and_then(|d| pyro_net::Url::parse(d.url.as_ref()).ok())
            .and_then(|url| pyro_net::cookies::partition_key(&url));
        Rc::new_cyclic(|this| PageDom {
            cookie_creation_url: Default::default(),
            this: this.clone(),
            frame_sized: Cell::new(false),
            sw_client: RefCell::new(None),
            sw_focus_seq: Cell::new(0),
            sw_controlled: Cell::new(false),
            sw_controller_epoch: Cell::new(0),
            nested_frame: Cell::new(false),
            window_chrome: Cell::default(),
            script_sizable: Cell::new(false),
            script_closable: Cell::new(false),
            window_closed: Cell::new(false),
            bar_props: Rc::new(RefCell::new([None, None, None, None, None, None])),
            base_viewport: RefCell::new(None),
            preference_overrides: RefCell::new(crate::preferences::PreferenceOverrides::default()),
            frame_resize_queued: Cell::new(false),
            frame_resize_next: Cell::new(None),
            frame_resize_wake: Cell::new(false),
            visual_gutters: Cell::new((0.0, 0.0)),
            visual_resize_due: Cell::new(false),
            visual_resize_queued: Cell::new(false),
            mobile: Cell::new(false),
            viewport_meta_seen: Cell::new(None),
            meta_resize_from: Cell::new(None),
            dom,
            id: NEXT_PAGE.fetch_add(1, Ordering::Relaxed),
            same_object_id: Cell::new(0),
            adopted_into: RefCell::new(std::rc::Weak::new()),
            disposed: Cell::new(false),
            navigated_away: Cell::new(false),
            has_claimable_preload: Cell::new(false),
            use_hosts: RefCell::new(Vec::new()),
            form_past_names: RefCell::default(),
            form_named_cache: RefCell::default(),
            detached: Cell::new(false),
            reusable_window: Cell::new(false),
            blank_requested: Cell::new(false),
            navigation_requests: Cell::new(0),
            document: Cell::new(document),
            scripting_disabled: Cell::new(false),
            popups_sandboxed: Cell::new(false),
            navigation_sandboxed: Cell::new(false),
            document_domain_sandboxed: Cell::new(false),
            document_domain: RefCell::new(Rc::new(RefCell::new(None))),
            forms_sandboxed: Cell::new(false),
            automatic_features_sandboxed: Cell::new(false),
            storage_access_sandboxed: Cell::new(false),
            presentation_sandboxed: Cell::new(false),
            digital_request: RefCell::new(None),
            digital_watch: RefCell::new(None),
            opaque_origin: Cell::new(false),
            csp_precursor_origin: RefCell::new(None),
            connection_allowlist: RefCell::new(None),
            integrity_policy: RefCell::new(None),
            cookie_site_context: Cell::new(if cookie_partition_key.is_some() {
                pyro_net::cookies::SiteContext::SameSite
            } else {
                pyro_net::cookies::SiteContext::CrossSite
            }),
            cookie_partition_key: RefCell::new(cookie_partition_key),
            notifications_denied_by_ancestors: Cell::new(false),
            isolation: Cell::new(0),
            anonymous: RefCell::new(None),
            credentialless_root: std::cell::OnceCell::new(),
            storage_access_granted: Cell::new(false),
            agent_cluster: RefCell::new(AgentCluster { group: AgentClusterGroup::default(), origin: "".into() }),
            origin_keyed: Cell::new(false),
            sticky_activation: Cell::new(false),
            automation_activation: Cell::new(false),
            flushing_iframes: Cell::new(false),
            render_blocking: Default::default(),
            connected_iframes: RefCell::new(FxHashSet::default()),
            muted_scripts: RefCell::new(FxHashSet::default()),
            sanitized_script_urls: RefCell::new(FxHashMap::default()),
            muted_script_pre_redirects: RefCell::new(FxHashMap::default()),
            fetched_scripts: RefCell::new(FxHashSet::default()),
            executed_scripts: RefCell::new(FxHashSet::default()),
            executed_full_script_urls: RefCell::new(FxHashMap::default()),
            js_profiling: Cell::new(false),
            revealed: Cell::new(false),
            crossdoc_nav_active: Cell::new(false),
            load_complete: Cell::new(false),
            inbound_transition: Cell::new(None),
            kept_opener_popups: Cell::new(0),
            next_navigation_user_activated: Cell::new(None),
            selectors: RefCell::new(SelectorCache::default()),
            names: Default::default(),
            collection_members: RefCell::default(),
            pending_release: RefCell::new(Vec::new()),
            after_task_stamp: Cell::new(None),
            flushed_body_bg: RefCell::new(None),
            timeline_time: Cell::new(None),
            current_script: Cell::new(None),
            current_script_document: Cell::new(None),
            realms: RefCell::new(FxHashMap::default()),
            listener_incumbents: RefCell::new(FxHashMap::default()),
            listener_locations: RefCell::new(FxHashMap::default()),
            main_world: RefCell::new(None),
            encoding_helpers: RefCell::new(FxHashMap::default()),
            blob_parts: RefCell::new(FxHashMap::default()),
            header_helpers: RefCell::new(FxHashMap::default()),
            url_params_helpers: RefCell::new(FxHashMap::default()),
            custom_elements: RefCell::new(crate::custom::Registry::default()),
            pinned: RefCell::new(FxHashMap::default()),
            node_wrappers: RefCell::new(Vec::new()),
            new_property_pins: RefCell::new(Vec::new()),
            window_keys: RefCell::new(Vec::new()),
            retired_window_keys: RefCell::new(Vec::new()),
            window_holders: RefCell::new(FxHashMap::default()),
            window_listeners: RefCell::new(FxHashMap::default()),
            same_objects: RefCell::new(FxHashMap::default()),
            viewport_targets: RefCell::new(Vec::new()),
            media_queries: RefCell::new(Vec::new()),
            container_queries: RefCell::new(Vec::new()),
            structured_clones: RefCell::new(FxHashMap::default()),
            worker_wire: RefCell::new(FxHashMap::default()),
            workers: RefCell::new(Vec::new()),
            define_properties: RefCell::new(FxHashMap::default()),
            pending_port_reconcile: RefCell::new(Vec::new()),
            last_removals: Cell::new(u64::MAX),
            next_event: Cell::new(1),
            error_reporting: Cell::new(false),
            error_event_world: Cell::new(None),
            reported_errors: Cell::new(0),
            event_clock: RefCell::new(None),
            event_unforgeables: RefCell::new(FxHashMap::default()),
            document_unforgeables: RefCell::new(FxHashMap::default()),
            animation_events: Default::default(),
            net: RefCell::new(None),
            cookie_observers: Default::default(),
            dbsc_observers: Default::default(),
            identity: RefCell::new(Default::default()),
            csp_reports: Default::default(),
            context_services: Default::default(),
            max_touch_points: Cell::new(0),
            permission_watchers: RefCell::new(Vec::new()),
            mutations: Default::default(),
            current_src: Default::default(),
            intersections: Default::default(),
            timeline: Default::default(),
            resizes: Default::default(),
            pending_scrolls: Default::default(),
            scroll_reported: Default::default(),
            cv_auto_states: Default::default(),
            cv_auto_check: Default::default(),
            scroll_clamp: Default::default(),
            pending_focus_fixup: Cell::new(false),
            submit_behaviors: RefCell::new(FxHashMap::default()),
            fetch_state: Default::default(),
            xhr_state: Default::default(),
            file_readers: Default::default(),
            local_storage: RefCell::new(Default::default()),
            session_storage: RefCell::new(Default::default()),
            opaque_storage: Default::default(),
            storage_handles: RefCell::new(Vec::new()),
            blob_storage_access: Cell::new(false),
            popups: RefCell::new(Vec::new()),
            window_name: RefCell::new(String::new()),
            pending_clipboard_change: Cell::new(false),
            document_pip: Cell::new(false),
            pip_peer: RefCell::new(std::rc::Weak::new()),
            outgoing_messages: std::cell::Cell::new(0),
            blob_urls: RefCell::new(FxHashMap::default()),
            preload_blobs: RefCell::new(FxHashMap::default()),
            pending_image_csp: RefCell::new(FxHashMap::default()),
            referrer: Default::default(),
            last_modified: std::cell::Cell::new(None),
            doc_last_modified: RefCell::new(FxHashMap::default()),
            document_status: std::cell::Cell::new(0),
            reflected_url_base: RefCell::new(None),
            hooks: RefCell::new(None),
            ready: RefCell::new(FxHashMap::default()),
            hidden: Cell::new(false),
            window_hidden: Cell::new(false),
            prerendering: Cell::new(false),
            prerender_cross_origin_frames: Cell::new(false),
            activation_start: Cell::new(0.0),
            activation_queue: RefCell::new(Vec::new()),
            transition_captures: RefCell::new(None),
            transition_quota: RefCell::new(None),
            unloading: Cell::new(false),
            before_unload_depth: Cell::new(0),
            ignore_opens_during_unload: Cell::new(0),
            before_unload_fired: Cell::new(false),
            timing: Cell::new(DocumentTiming::default()),
            resource_timings: Default::default(),
            focus_values: RefCell::new(FxHashMap::default()),
            focusgroup_memory: RefCell::new(FxHashMap::default()),
            multifield_inputs: RefCell::new(FxHashMap::default()),
            extensions: crate::extensions::ExtensionMap::new(),
            dispose_hooks: RefCell::new(Vec::new()),
            html_in_canvas: Default::default(),
            pre_paint_render: RefCell::new(None),
            suppressed_render: RefCell::new(None),
            aria_refs: RefCell::new(FxHashMap::default()),
            focus_transition: RefCell::new(None),
            editing_target: Cell::new(None),
            last_selected_control: Cell::new(None),
            caret_hidden: Cell::new(false),
            clicking: RefCell::new(Vec::new()),
            submitting: RefCell::new(Vec::new()),
            hovered: Cell::new(None),
            images: RefCell::new(FxHashMap::default()),
            kept_loading_images: RefCell::new(FxHashSet::default()),
            available_images: RefCell::new(Vec::new()),
            css_image_dims: RefCell::new(FxHashMap::default()),
            css_image_gen: Cell::new(0),
            node_ambient: RefCell::new(FxHashMap::default()),
            bfcache_reasons: RefCell::new(Vec::new()),
            open_websockets: Cell::new(0),
            open_rtc: Cell::new(0),
            live_media_tracks: Cell::new(0),
            keyboard_locked: Cell::new(false),
            bfcache_gate: Arc::new(BfCacheGate::default()),
            bfcache_owner: RefCell::new(BfCacheOwner::None),
            bfcache_deferred: RefCell::new(Vec::new()),
            not_restored_reasons: RefCell::new(None),
            svg_images_broken: RefCell::new(FxHashMap::default()),
            images_sweep_at: Cell::new(64),
            image_decodes: RefCell::new(FxHashMap::default()),
            autofocus_candidates: RefCell::new(Vec::new()),
            autofocus_processed: Cell::new(false),
            had_url_target: Cell::new(false),
            image_bytes: RefCell::new(FxHashMap::default()),
            image_bytes_kept: Cell::new((0, 0)),
            image_bytes_refused: Cell::new(0),
            canvas_surfaces: RefCell::new(Vec::new()),
            canvas_clean_flags: RefCell::new(FxHashMap::default()),
            webgl_drawn_canvases: RefCell::new(FxHashSet::default()),
            webgl_bitmaps: RefCell::new(FxHashMap::default()),
            canvas_placeholders: RefCell::new(Vec::new()),
            canvas_commits: RefCell::new(Vec::new()),
            canvas_used: Cell::new(false),
            image_anim_state: RefCell::new(FxHashMap::default()),
            image_anim_dom_version: Cell::new(u64::MAX),
            media: Default::default(),
            pointer: RefCell::new(None),
            pointer_from_touch: Cell::new(false),
            wheel_latch: Cell::new(None),
            hover_update_queued: Cell::new(false),
            hover_dirty_on_frame: Cell::new(false),
            hover_check_stamp: Cell::new(None),
            hover_trail: RefCell::new(Default::default()),
            press_targets: Cell::new([None; 5]),
            pressed_pseudo: Cell::new(None),
            opened_select_on_down: Cell::new(None),
            scrollbar_drag: Cell::new(None),
            compat_mouse_suppressed: Cell::new(false),
            drag_candidate: Cell::new(None),
            text_drag: Cell::new(None),
            control_drag: Cell::new(None),
            drag: RefCell::new(None),
            selection: RefCell::new(None),
            selectionchange_pending: RefCell::new(FxHashSet::default()),
            highlights: RefCell::new(Vec::new()),
            target_text: RefCell::new(Vec::new()),
            pending_fragment: RefCell::new(None),
            sequential_start: Cell::new(None),
            sequential_start_range: RefCell::new(None),
            sequential_start_tabindex: Cell::new(None),
            sequential_start_column: Cell::new(None),
            undo: RefCell::new(Default::default()),
            typing_values: Default::default(),
            script_parser: RefCell::new(None),
            script_parser_active: Cell::new(false),
            parser_aborted: Cell::new(false),
            script_parser_doc: Cell::new(None),
            script_parser_close: Cell::new(false),
            script_nesting: Cell::new(0),
            tt_eval_level: Cell::new(0),
            network_parser: RefCell::new(None),
            network_parser_lent: Cell::new(false),
            written_scripts: RefCell::new(Vec::new()),
            written_pending: Cell::new(None),
            ignore_destructive_writes: Cell::new(0),
            space_target: Cell::new(None),
            option_typeahead: RefCell::new((None, String::new(), 0.0)),
            pointer_modality: Cell::new(false),
            failed_script_focus: Cell::new(false),
            mouse_capture: Cell::new(Default::default()),
            mouse_object_target: Cell::new(None),
            compat_mouse_hovered: Cell::new(None),
            touch_long_press: Cell::new(0),
            touch_long_press_fired: Cell::new(false),
            dialog_returns: RefCell::new(FxHashMap::default()),
            popover: Default::default(),
            interest: Default::default(),
            permission_elements: Default::default(),
            nonces: RefCell::new(FxHashMap::default()),
            sheet_models: RefCell::new(FxHashMap::default()),
            dirty_style_sheets: RefCell::new(Vec::new()),
            dirty_constructed_sheets: RefCell::new(Vec::new()),
            has_dirty_cssom_sheets: Cell::new(false),
            sheet_flags: RefCell::new(FxHashMap::default()),
            imported_sheets: RefCell::new(FxHashMap::default()),
            sheet_responses: RefCell::default(),
            cached_stylesheets: RefCell::new(FxHashMap::default()),
            sheet_hrefs: RefCell::default(),
            adopted_sheets: RefCell::new(FxHashMap::default()),
            import_map_rules: crate::css_modules::new_import_map_rules(),
            css_module_sheets: RefCell::new(FxHashMap::default()),
            pending_css_adopted: RefCell::new(FxHashMap::default()),
            pending_adopted_js_sync: RefCell::new(Vec::new()),
            css_font_faces: RefCell::new(None),
            css_font_faces_tree_version: Cell::new(u64::MAX),
            canvas_faces: RefCell::new((0, Rc::default())),
            canvas_face_cache: RefCell::new(None),
            svg_text_cache: RefCell::new((0, FxHashMap::default())),
            posted_tasks: Cell::new(0),
            web_tasks: Default::default(),
            completely_loaded: Cell::new(false),
            input_activation: Cell::new(None),
            delegated_fullscreen: Cell::new(None),
            delegated_payment: Cell::new(None),
            debugger_gesture: Cell::new(false),
            fullscreen_stack: RefCell::new(Vec::new()),
            fullscreen_keyboard_locks: RefCell::new(Vec::new()),
            fullscreen_escape_down_at: Cell::new(None),
            fullscreen_exit_pending: Cell::new(false),
            pointer_lock: RefCell::new(Default::default()),
            permissions_policy: RefCell::default(),
            document_policy: RefCell::default(),
            fullscreen_implicit: RefCell::new(Vec::new()),
            media_frame_rendered: Cell::new(true),
            media_audio_blocked: Cell::new(false),
            paint_worklet: RefCell::new(None),
            paint_worklet_second: RefCell::new(None),
            paint_worklet_defs: RefCell::new(Default::default()),
            paint_worklet_modules: Default::default(),
            animation_worklet: RefCell::new(None),
            animation_worklet_modules: Default::default(),
            layout_worklet_engine: RefCell::new(None),
            layout_worklet: RefCell::new(None),
            layout_worklet_modules: Default::default(),
            audio_worklets: RefCell::new(Vec::new()),
            range_drag: RefCell::new(None),
            resize_drag: RefCell::new(None),
            dispatching_load: Cell::new(false),
            opaque_origin_token: Cell::new(None),
            origin_key_override: RefCell::new(None),
            storage_top: Cell::new(None),
            storage_top_root: Cell::new(None),
            planned_navigations: RefCell::new(Vec::new()),
            navigation_started: Cell::new(0),
            planned_navigation_seq: Cell::new(0),
            iframe_load_in_progress: Cell::new(false),
            mute_iframe_load: Cell::new(false),
            rejection_batch: RefCell::new(None),
            font_loads: Cell::new(0),
            load_layout_since: Cell::new(None),
            load_layout_version: Cell::new((0, 0)),
            has_animations_module: Cell::new(false),
            has_view_transition_module: Cell::new(false),
            named_fallback: RefCell::new(crate::window::NamedFallbackState::default()),
            created: std::time::Instant::now(),
            used_font_families: RefCell::new(None),
            files: RefCell::new(FxHashMap::default()),
            file_generations: RefCell::new(FxHashMap::default()),
            file_generation: Cell::new(0),
            layout: RefCell::new({
                let mut layout = pyro_dom::layout::Layout::new(document);
                layout.set_text_cells(Some(crate::svg_text::text_cells(this.clone())));
                layout
            }),
            frame_viewport: RefCell::new(None),
            image_document_url: RefCell::new(None),
            responsive_frames: RefCell::new(None),
            responsive_frames_running: Cell::new(false),
        })
    }

    /// Set before installing realms. Share local storage per browser context
    /// and session storage per top-level page across document replacements.
    pub fn set_storage_namespaces(
        self: &Rc<Self>,
        local: crate::storage::StorageNamespace,
        session: crate::storage::StorageNamespace,
    ) {
        // Attached pages receive other pages' `storage` events.
        local.attach(self);
        session.attach(self);
        *self.local_storage.borrow_mut() = local;
        *self.session_storage.borrow_mut() = session;
    }

    /// Shares the browser context's permissions and clipboard.
    /// Also where a new document of a context with service worker
    /// registrations finds its controller (one emptiness test otherwise).
    pub fn set_context_services(&self, services: Rc<crate::navigator_extras::ContextServices>) {
        *self.context_services.borrow_mut() = services;
        if let Some(this) = self.this.upgrade() {
            crate::service_worker::document_created(&this);
        }
    }
    /// The document is shown in a child frame (set before the context services).
    pub fn set_nested_frame(&self, nested: bool) {
        self.nested_frame.set(nested);
        self.layout.borrow_mut().set_nested_frame(nested);
    }
    pub fn is_nested_frame(&self) -> bool {
        self.nested_frame.get()
    }
    pub fn frame_viewport_placement(&self) -> Option<(f64, f64, f64, f64)> {
        self.hooks().and_then(|h| h.frame_viewport_placement())
    }
    /// Install the origin identity committed by the frame loader, including its opaque token.
    pub fn set_window_agent_cluster(&self, group: AgentClusterGroup, origin: String) {
        *self.agent_cluster.borrow_mut() = AgentCluster { group, origin: origin.into() };
    }

    pub(crate) fn agent_cluster(&self) -> AgentCluster {
        self.agent_cluster.borrow().clone()
    }

    pub(crate) fn inherit_agent_cluster(&self, cluster: AgentCluster) {
        *self.agent_cluster.borrow_mut() = cluster;
    }

    /// The embedder's identity for the document's origin, used when that origin is opaque.
    pub fn set_opaque_origin_token(&self, token: u64) {
        self.opaque_origin_token.set(Some(token));
    }
    /// A key that is equal for two documents exactly when their origins are the same: the tuple
    /// origin's serialization, or for an opaque origin `opaque:<identity>` (an opaque origin is equal
    /// only to itself, though every one serializes as "null").
    pub fn origin_key(&self) -> String {
        if let Some(owner) = self.origin_key_override.borrow().as_ref() {
            return owner.clone();
        }
        if !self.has_opaque_origin() {
            if let Some(origin) = crate::storage::document_origin(self) {
                return origin;
            }
        }
        match self.opaque_origin_token.get() {
            Some(token) => format!("opaque:{token}"),
            None => format!("opaque-document:{}", self.id()),
        }
    }
    /// The id of this document's top-level document (itself for one), see `storage_top`.
    pub fn set_sw_focus_seq(&self, seq: u64) {
        self.sw_focus_seq.set(seq);
    }

    pub fn sw_focus_seq(&self) -> u64 {
        self.sw_focus_seq.get()
    }

    pub fn storage_top_id(&self) -> u64 {
        self.storage_top.get().or(self.storage_top_root.get()).unwrap_or(self.id)
    }
    /// Set by the embedder for a frame: its parent's `storage_top_id`.
    pub fn set_storage_top_id(&self, top: Option<u64>) {
        self.storage_top.set(top);
    }
    /// A worker takes its creator's: `frame_top` (its `storage_top` when it is a frame's) and `top` (its
    /// `storage_top_id`).
    pub(crate) fn inherit_storage_top(&self, frame_top: Option<u64>, top: u64) {
        self.storage_top.set(frame_top);
        self.storage_top_root.set(Some(top));
    }
    /// The top-level site of the document's storage key for the areas keyed by it: its site, plus the
    /// credentialless nonce (`storage_partition_key`); with no site (an opaque sandboxed popup, a
    /// `data:` or `file:` top-level document, and everything below one) a stand-in unique to the
    /// top-level document, so such a document or frame never shares storage with another opaque top
    /// or with the first-party storage of its origin.
    pub fn storage_top_site(&self) -> Option<String> {
        Some(self.storage_partition_key().unwrap_or_else(|| format!("opaque-top:{}", self.storage_top_id())))
    }
    /// The top-level site a cross-site-embedded frame's areas are partitioned under (`storage::partitioned_key`).
    pub(crate) fn embedded_top_site(&self) -> Option<String> {
        self.cookie_partition_key().or_else(|| self.storage_top.get().map(|top| format!("opaque-top:{top}")))
    }
    pub(crate) fn set_origin_key_override(&self, key: Option<String>) {
        *self.origin_key_override.borrow_mut() = key;
    }
    /// Whether the window's `load` event is being dispatched right now.
    pub fn is_dispatching_load(&self) -> bool {
        self.dispatching_load.get()
    }
    /// Whether the document's permissions policy allows `fullscreen`.
    pub fn fullscreen_allowed(&self) -> bool {
        crate::permissions_policy::feature_allowed(self, "fullscreen")
    }
    /// Whether the document's permissions policy allows `compute-pressure`.
    pub fn compute_pressure_allowed(&self) -> bool {
        crate::permissions_policy::feature_allowed(self, "compute-pressure")
    }
    /// Whether the document's permissions policy allows `media-playback-while-not-visible`.
    pub fn media_while_hidden_allowed(&self) -> bool {
        crate::permissions_policy::feature_allowed(self, "media-playback-while-not-visible")
    }
    /// Whether the document's permissions policy allows `autoplay`.
    ///
    /// Top-level documents are never blocked by `Permissions-Policy: autoplay=()`
    /// (the policy only governs child frames).
    pub fn autoplay_policy_allowed(&self) -> bool {
        !self.is_child_frame() || crate::permissions_policy::feature_allowed(self, "autoplay")
    }
    pub fn context_services(&self) -> Rc<crate::navigator_extras::ContextServices> {
        self.context_services.borrow().clone()
    }
    /// `navigator.maxTouchPoints`; nonzero also means touch input is
    /// emulated (`Emulation.setTouchEmulationEnabled`).
    pub fn set_max_touch_points(&self, points: u32) {
        self.max_touch_points.set(points);
        if points > 0 {
            let realms: Vec<_> = self.realms.borrow().values().filter_map(|r| r.upgrade()).collect();
            for realm in realms {
                if realm.is_deferred() {
                    continue;
                }
                if let Ok(s) = realm.scope() {
                    if let Err(e) = crate::handlers::define_touch_handlers(&s) {
                        s.report_exception(&e);
                    }
                }
            }
        }
    }
    pub fn max_touch_points(&self) -> u32 {
        self.max_touch_points.get()
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// A weak handle to this page (for a registry a cross-thread task finds it in by `id`).
    pub(crate) fn weak_self(&self) -> std::rc::Weak<PageDom> {
        self.this.clone()
    }

    /// File API "obtain a blob object": the bytes and type of a live `URL.createObjectURL` URL
    /// of the context's blob URL store that this document's origin and storage partition may
    /// resolve (a frame of the same origin and top-level site, a worker, as well as the creator).
    pub fn blob_url(&self, url: &str) -> Option<(bytes::Bytes, String)> {
        let entry = self.context_services().blob_urls.get(url)?;
        // The creating document needs no check; any other global's origin is read from its DOM,
        // which a caller inside a DOM mutation cannot lend (that one resolves nothing).
        if entry.owner != self.id()
            && (self.dom.try_borrow().is_err()
                || entry.origin != self.origin_key()
                || !entry.may_resolve(&self.blob_partition(), self, url))
        {
            return None;
        }
        Some((entry.bytes, entry.mime))
    }

    /// Takes a `blob:` URL entry captured synchronously when `<link rel=preload|modulepreload|prefetch>`
    /// was connected or updated, before a subsequent `URL.revokeObjectURL` in the same JS turn.
    pub fn take_preload_blob(&self, node: NodeId, url: &str) -> Option<(bytes::Bytes, String)> {
        self.preload_blobs.borrow_mut().remove(&(node, url.to_owned()))
    }

    /// Takes the CSP policy snapshot captured when `node`'s pending `<img>` load/update was
    /// initiated (`None` if no snapshot was captured; `Some(None)` if no policy existed then).
    pub fn take_image_csp(&self, node: NodeId) -> Option<Option<std::sync::Arc<pyro_net::csp::PolicyList>>> {
        self.pending_image_csp.borrow_mut().remove(&node).map(|(_, p)| p)
    }

    /// `PageDom::id` of the document that created the live blob URL `url` of the context's store (a
    /// worker's creator is its worker's id, which names no document); the creator's own policies
    /// are what a document opened from the URL has.
    pub fn blob_url_owner(&self, url: &str) -> Option<u64> {
        self.context_services().blob_urls.get(url).map(|entry| entry.owner)
    }

    /// Embedder policy and reporting configuration of the environment that created the live blob URL
    /// `url` (HTML / COEP: a worker created from a blob URL inherits its creator's COEP, not the
    /// worker owner's).
    pub fn blob_url_embedder(&self, url: &str) -> Option<(pyro_net::EmbedderPolicy, pyro_net::EmbedderReporting)> {
        self.context_services().blob_urls.get(url).map(|entry| (entry.embedder_policy, entry.embedder_reporting))
    }

    /// File API "obtain a blob object" for a navigation to a blob URL, asked through this document
    /// (the navigating frame's, or for a frame navigation its embedding document): the entry must be
    /// of the URL's origin (`url_origin`: `"null"` for an opaque creator, whose entries only name it
    /// by an `opaque` key). A top-level navigation takes it whatever top-level site made it (Chrome's
    /// does: the opened document is the creator's origin, and a cross-site creator's `window.open`
    /// is `noopener`, [`PageDom::blob_navigation_forces_noopener`]); a frame navigation only within
    /// this document's [`PageDom::blob_partition`], as a frame of another top-level site has none.
    pub fn blob_url_for_navigation(&self, url: &str, url_origin: &str, top_level: bool) -> Option<(bytes::Bytes, String)> {
        let entry = self.context_services().blob_urls.get(url)?;
        // An opaque origin is equal only to itself (every one serializes as "null"): its blob URLs navigate
        // for a document of that origin (the creator, or a popup whose initial about:blank shares its token).
        if !entry.navigable_from(url_origin, || self.origin_key()) {
            return None;
        }
        // A frame navigation stays within the storage key the new document of the frame will have: `self`
        // is the embedding document, the new document is of the blob's origin below it (so a cross-site
        // frame that replaces itself with its own blob URL, whose partition is that of a document of its
        // origin below the top-level site, finds it).
        if !top_level && entry.partition != self.blob_partition_of_child(url_origin) {
            return None;
        }
        Some((entry.bytes, entry.mime))
    }

    /// HTML "window open steps" / "follow the hyperlink": a navigation to a blob URL of another
    /// top-level site's storage partition than this document's opens its window as `noopener`
    /// (Chrome, storage partitioning of blob URLs).
    pub fn blob_navigation_forces_noopener(&self, url: &str) -> bool {
        url.starts_with("blob:")
            && self.context_services().blob_urls.get(url).is_some_and(|entry| entry.partition != self.blob_partition())
    }

    /// The storage partition blob URL entries are kept under: the top-level site of the document's
    /// storage key plus its cross-site ancestor chain bit (an A-B-A frame's inner A does not share
    /// the blob URL store of the first-party A, as it has its own storage: `storage::partitioned_key`).
    pub fn blob_partition(&self) -> Option<String> {
        // A top-level document without a site (opaque top) has a partition of its own, not the `None`
        // that every such document would share.
        let key = self.storage_top_site().expect("always a site");
        if self.cookie_site_context() == pyro_net::cookies::SiteContext::CrossSite {
            return Some(format!("{key}#cross-site-ancestor"));
        }
        Some(key)
    }

    /// The blob partition a document of origin `child_origin` embedded by this document has (as
    /// `blob_partition` of that document: the top-level site of this one, with the cross-site ancestor bit
    /// unless the child is at the top-level site below a same-site chain only).
    pub fn blob_partition_of_child(&self, child_origin: &str) -> Option<String> {
        let top = self.storage_top_site()?;
        let own_site = pyro_net::Url::parse(child_origin).ok().and_then(|url| pyro_net::cookies::partition_key(&url));
        let same_site = own_site.is_some()
            && own_site == self.cookie_partition_key()
            && self.cookie_site_context() == pyro_net::cookies::SiteContext::SameSite;
        Some(if same_site { top } else { format!("{top}#cross-site-ancestor") })
    }

    /// Number of live object URLs registered by the current document.
    pub fn blob_url_count(&self) -> usize {
        self.context_services().blob_urls.count_owner(self.id())
    }

    /// Ends this document's object URLs (it is replaced, removed or ended).
    fn revoke_blob_urls(&self) {
        drop(self.blob_urls.take());
        self.context_services().blob_urls.remove_owner(self.id());
    }
    pub(crate) fn window_chrome(&self) -> (bool, i32, i32) {
        self.window_chrome.get()
    }
    pub fn set_window_chrome(&self, is_popup: bool, left: i32, top: i32) {
        self.window_chrome.set((is_popup, left, top));
    }
    pub fn set_script_sizable(&self, sizable: bool) {
        self.script_sizable.set(sizable);
    }
    pub fn set_script_closable(&self, closable: bool) {
        self.script_closable.set(closable);
    }
    pub(crate) fn is_script_closable(&self) -> bool {
        self.script_closable.get() && !self.nested_frame.get()
    }
    pub fn set_window_closed(&self, closed: bool) {
        self.window_closed.set(closed);
    }

    pub fn set_image_document_url(&self, url: Option<&str>) {
        *self.image_document_url.borrow_mut() = url.map(str::to_owned);
    }

    pub fn is_image_document_url(&self, url: &str) -> bool {
        self.image_document_url.borrow().as_deref() == Some(url)
    }
    pub fn is_window_closed(&self) -> bool {
        self.window_closed.get()
    }

    pub fn screen_position(&self) -> (i32, i32) {
        let (_, left, top) = self.window_chrome.get();
        (left, top)
    }

    pub(crate) fn bars_visible(&self) -> bool {
        // BarProp.visible: false once the window has no browsing context (its frame was removed,
        // its popup discarded), as in Chrome (WPT the-window-object/BarProp); else not a popup.
        self.is_fully_active() && !self.window_chrome.get().0
    }

    /// Hands the document the old state of the one it replaces, for its `pagereveal`.
    pub fn set_inbound_transition(&self, from: crate::view_transition::Outbound) {
        self.inbound_transition.set(Some(from));
    }

    /// `window.open` made a window that keeps its opener (the count only grows).
    pub(crate) fn note_kept_opener_popup(&self) {
        self.kept_opener_popups.set(self.kept_opener_popups.get().wrapping_add(1));
    }

    /// How many windows with an opener this document has opened so far.
    pub fn kept_opener_popups(&self) -> u32 {
        self.kept_opener_popups.get()
    }

    pub fn set_next_navigation_user_activated(&self, v: bool) {
        self.next_navigation_user_activated.set(Some(v));
    }

    pub fn take_next_navigation_user_activated(&self) -> Option<bool> {
        self.next_navigation_user_activated.take()
    }

    /// Frees the old state still waiting for `pagereveal` (it expired: the document never revealed).
    pub fn drop_inbound_transition(&self) {
        self.inbound_transition.set(None);
    }

    /// Whether an old state waits for the document's `pagereveal`.
    pub fn has_inbound_transition(&self) -> bool {
        let held = self.inbound_transition.take();
        let has = held.is_some();
        self.inbound_transition.set(held);
        has
    }

    /// Whether the document was revealed (its `pagereveal` fired: HTML "has been revealed").
    pub fn is_revealed(&self) -> bool {
        self.revealed.get()
    }

    /// Updates active `@navigation` URLs and `:navigation-source` element on the document,
    /// invalidating styles so `getComputedStyle` and renders observe the change immediately.
    pub fn set_navigation_state(
        &self,
        urls: Option<(Option<String>, Option<String>, Option<String>)>,
        source: Option<NodeId>,
    ) {
        let mut changed = false;
        if let Ok(mut dom) = self.dom.try_borrow_mut() {
            let next_urls = urls.unwrap_or((None, None, None));
            if dom.set_navigation_urls(next_urls) {
                changed = true;
            }
            if dom.navigation_source() != source {
                dom.set_navigation_source(source);
                changed = true;
            }
        }
        if changed {
            if let Ok(mut layout) = self.layout.try_borrow_mut() {
                layout.style_mut().invalidate();
            }
        }
    }

    /// Clears active `@navigation` URLs and `:navigation-source` element.
    pub fn clear_navigation_state(&self) {
        self.crossdoc_nav_active.set(false);
        self.set_navigation_state(None, None);
    }

    /// Marks the inbound cross-document `@navigation` URLs active until both `load` and
    /// `pagereveal` have finished on this document.
    pub fn set_crossdoc_navigation(&self, urls: (Option<String>, Option<String>, Option<String>)) {
        self.crossdoc_nav_active.set(true);
        self.set_navigation_state(Some(urls), None);
    }

    /// Whether an inbound cross-document `@navigation` state is active waiting for reveal.
    pub fn has_crossdoc_navigation(&self) -> bool {
        self.crossdoc_nav_active.get()
    }

    /// Records that the document's `load` event completed and clears any inbound
    /// cross-document `@navigation` state if `pagereveal` already fired.
    pub fn mark_load_complete(&self) {
        self.load_complete.set(true);
        self.clear_crossdoc_if_done();
    }

    /// Clears inbound cross-document `@navigation` state once both `revealed` and `load` finished.
    pub fn clear_crossdoc_if_done(&self) {
        if self.crossdoc_nav_active.get() && self.revealed.get() && self.load_complete.get() {
            self.clear_navigation_state();
        }
    }

    pub fn is_disposed(&self) -> bool {
        self.disposed.get()
    }

    /// Forgets the sequential focus navigation starting point (HTML: the Navigation API's focus
    /// reset): with nothing focused, the next Tab starts from the top of the document.
    pub fn clear_sequential_focus_start(&self) {
        self.sequential_start.set(None);
        self.sequential_start_range.borrow_mut().take();
        self.sequential_start_tabindex.set(None);
        self.sequential_start_column.set(None);
    }

    /// Whether this document is still its navigable's active document (not disposed and not
    /// replaced by a committed navigation).
    pub fn is_active_document(&self) -> bool {
        !self.disposed.get() && !self.navigated_away.get()
    }

    /// Marks this document as replaced by a navigation in its navigable.
    pub fn set_navigated_away(&self) {
        self.navigated_away.set(true);
    }

    /// HTML "fully active", as far as script of the document can tell: the
    /// document was not replaced by a navigation and its frame was not
    /// removed. Callbacks of a document that is not fully active do not run
    /// ("check if we can run script").
    pub fn is_fully_active(&self) -> bool {
        !self.disposed.get()
            && !self.detached.get()
            && !self.bfcache_gate.is_in_bfcache()
            && !self.hooks.borrow().as_ref().is_some_and(|h| h.frame_detached())
    }

    /// Whether this is a worker global whose closing flag is set (HTML "close a worker").
    pub fn worker_closing(&self) -> bool {
        self.hooks.borrow().as_ref().is_some_and(|h| h.worker_closing())
    }

    /// Release document-owned binding state before disposing its realms.
    /// Call once on navigation/page teardown, on the browser thread at a safe
    /// point with no DOM borrow. Idempotent; a disposed PageDom cannot be reused.
    /// Shared context networking/storage handles remain valid for other pages.
    pub fn dispose(&self) {
        if self.disposed.replace(true) {
            return;
        }
        // Snapshot the document's origin before hooks are dropped so non-active documents (e.g.
        // navigated-away iframes) still know their origin for `document.open()` checks.
        if self.origin_key_override.borrow().is_none() {
            let key = self.origin_key();
            *self.origin_key_override.borrow_mut() = Some(key);
        }
        // Reports the document queued in this task still go out (`reporting_store`).
        crate::csp_report::flush_pending(self);
        if !self.detached.replace(true) {
            crate::popup::close_document_pips(self);
            crate::popup::document_pip_left(self);
            crate::image_decode::reject_all_in_document(self);
            self.release_activity();
        }
        crate::custom::release_document(self);
        crate::edit_context::release_document(self);
        crate::eme::release_document(self);
        crate::payment::release_document(self);
        crate::webmcp::release_document(self);
        let hooks: Vec<_> = self.dispose_hooks.borrow_mut().drain(..).collect();
        for hook in hooks {
            hook(self);
        }
        self.extensions.clear();
        self.timeline.release_entries();
        self.realms.borrow_mut().clear();
        drop(self.main_world.take());
    }

    /// Returns per-page extension state of type `T`, inserting `T::default()` if absent.
    pub fn ext<T: 'static + Default>(&self) -> Rc<T> {
        self.extensions.get_or_default::<T>()
    }

    /// Returns per-page extension state of type `T`, computing `init()` if absent.
    pub fn ext_with<T: 'static>(&self, init: impl FnOnce() -> T) -> Rc<T> {
        self.extensions.get_or_init(init)
    }

    /// Returns per-page extension state of type `T` if previously inserted.
    pub fn get_ext<T: 'static>(&self) -> Option<Rc<T>> {
        self.extensions.get::<T>()
    }

    /// Registers a one-shot hook to run when [`PageDom::dispose`] tears this page down.
    pub fn on_dispose(&self, hook: impl FnOnce(&PageDom) + 'static) {
        self.dispose_hooks.borrow_mut().push(Box::new(hook));
    }

    /// The document's frame navigated away from it, but script of other
    /// documents may still hold it: HTML keeps such a Document usable, only
    /// not fully active. Everything the document does on its own ends here
    /// (loads, timers' owners, observers, workers, ports, focus, its window
    /// as an event target, the embedder hooks) and every root the bindings
    /// held into its realms is dropped, so that the realms can linger
    /// (`pyro_js::Realm::linger`) and go when nothing reaches them. DOM calls
    /// on it keep working. [`PageDom::dispose`] later finishes it.
    pub fn detach(&self) {
        crate::csp_report::flush_pending(self);
        if self.disposed.get() || self.detached.replace(true) {
            return;
        }
        // Its Document Picture-in-Picture windows close with it, and it closes its own window's opener's
        // record of it when it is a Picture-in-Picture window's document that a navigation replaced.
        crate::popup::close_document_pips(self);
        crate::popup::document_pip_left(self);
        crate::image_decode::reject_all_in_document(self);
        crate::webmcp::release_document(self);
        self.release_activity();
    }

    /// Marks the document as an initial about:blank one whose Window the
    /// next same-origin document may reuse; set before its realm is made.
    /// The document's Document-Isolation-Policy: its own response's, or for a local-scheme document
    /// its creator's. Same-origin documents of different policies are different agent clusters:
    /// the embedder treats them as cross-origin for scripting access and Window reuse.
    pub fn set_document_isolation(&self, policy: u8) {
        self.isolation.set(policy);
    }

    pub fn document_isolation(&self) -> u8 {
        self.isolation.get()
    }

    pub fn set_reusable_window(&self, reusable: bool) {
        self.reusable_window.set(reusable);
    }

    /// Whether [`PageDom::set_reusable_window`] marked the document.
    pub fn reusable_window(&self) -> bool {
        self.reusable_window.get()
    }

    /// The owner's `src` (empty or about:blank) navigated to about:blank,
    /// which this initial document serves. Browsers reuse its Window only
    /// for a navigation that starts before that load (WPT
    /// window-reuse-in-nested-browsing-contexts).
    pub fn note_blank_requested(&self) {
        self.blank_requested.set(true);
    }

    /// Whether [`PageDom::note_blank_requested`] ran.
    pub fn blank_requested(&self) -> bool {
        self.blank_requested.get()
    }

    /// Whether [`PageDom::detach`] (or `dispose`) ran.
    pub fn is_detached(&self) -> bool {
        self.detached.get()
    }

    /// Whether this document or its embedder frame has detached.
    pub fn is_frame_detached(&self) -> bool {
        self.detached.get() || self.hooks.borrow().as_ref().is_some_and(|h| h.frame_detached())
    }

    /// Whether `realm` belongs to this document.
    pub fn owns_realm(&self, realm: pyro_js::RealmId) -> bool {
        self.realms.borrow().contains_key(&realm)
    }

    fn release_activity(&self) {
        crate::profiler::page_gone(self);
        self.web_tasks.clear();
        self.transition_captures.borrow_mut().take();
        crate::input::clear_document_focus(self);
        self.clear_render_blocking(true);
        self.dom.borrow_mut().unwatch_iframes(self.document());
        self.names.clear();
        self.connected_iframes.borrow_mut().clear();
        crate::fetch::dispose(self);
        crate::credentials::dispose(self);
        crate::websocket::dispose(self);
        crate::webtransport::dispose(self);
        crate::direct_sockets::dispose(self);
        self.cookie_observers.borrow_mut().clear();
        crate::dbsc_observer::dispose(self);
        if self.disposed.get() {
            crate::xhr::dispose(self);
        } else {
            crate::xhr::detach_page(self);
        }
        crate::resource_timing::dispose(self);
        crate::file_reader::dispose(self);
        crate::crypto_subtle::public_key::cancel(self.id(), None);
        crate::mutation_observer::dispose(self);
        crate::intersection_observer::dispose(self);
        crate::resize_observer::dispose(self);
        crate::worker::dispose(self);
        crate::message_channel::dispose(self);
        crate::web_locks::dispose(self);
        crate::usb::dispose(self);
        drop(self.paint_worklet.take());
        drop(self.paint_worklet_second.take());
        drop(self.animation_worklet.take());
        drop(self.layout_worklet.take());
        drop(self.layout_worklet_engine.take());
        crate::audio_worklet::dispose(self);
        crate::service_worker::client_gone(self);
        crate::indexeddb::dispose(self);
        crate::media::dispose(self);
        crate::media_stream::release_document(self);
        // Drop roots and embedder hooks outside RefCell borrows: destructors
        // can release wrappers or other resources owned by this page.
        drop(self.hooks.take());
        drop(self.net.take());
        drop(self.pinned.take());
        self.unkeep_all_nodes();
        drop(self.window_holders.take());
        drop(self.window_listeners.take());
        drop(self.same_objects.take());
        drop(self.permission_watchers.take());
        drop(self.structured_clones.take());
        drop(self.worker_wire.take());
        drop(self.define_properties.take());
        drop(self.event_unforgeables.take());
        drop(self.document_unforgeables.take());
        drop(self.event_clock.take());
        self.animation_events.clear();
        drop(self.pending_port_reconcile.take());
        drop(self.encoding_helpers.take());
        drop(self.blob_parts.take());
        drop(self.header_helpers.take());
        drop(self.url_params_helpers.take());
        // A drag in flight owns a Persistent to its DataTransfer wrapper.
        drop(self.drag.take());
        // The selection owns Persistents to its Range wrappers.
        drop(self.selection.take());
        self.typing_values.take();
        // Highlights hold their ranges' nodes.
        drop(self.highlights.take());
        drop(self.target_text.take());
        self.pre_paint_render.take();
        self.suppressed_render.take();
        self.pending_fragment.take();
        self.sequential_start.take();
        self.sequential_start_range.take();
        self.sequential_start_tabindex.take();
        self.sequential_start_column.take();
        self.opaque_storage.clear();
        self.revoke_blob_urls();
        drop(self.reflected_url_base.take());
        crate::custom::release_document(self);
        let windows = self.window_keys.take();
        self.retired_window_keys.borrow_mut().extend(windows.iter().copied());
        let mut dom = self.dom.borrow_mut();
        for (doc, key) in windows {
            dom.set_document_window(doc, None);
            dom.forget_target(key);
        }
    }
    pub fn document(&self) -> NodeId {
        self.document.get()
    }
    /// Switches the displayed document (navigation commit). A realm's global
    /// `document` stays the document it was installed with (a window's
    /// document never changes): script of the new document runs in a new
    /// realm, as a navigation makes one.
    pub fn set_document(&self, doc: NodeId) {
        crate::input::clear_document_focus(self);
        self.clear_render_blocking(false);
        {
            let mut dom = self.dom.borrow_mut();
            dom.unwatch_iframes(self.document());
            dom.watch_iframes(doc).expect("replacement document");
        }
        self.connected_iframes.borrow_mut().clear();
        self.document.set(doc);
        self.note_document_scripting();
        self.opaque_storage.clear();
        // Object URLs belong to the replaced document.
        crate::media::mse_playback::clear_urls(self);
        self.revoke_blob_urls();
        drop(self.reflected_url_base.take());
        let viewport = self.layout.borrow().viewport().clone();
        let mut layout = pyro_dom::layout::Layout::with_viewport(doc, viewport);
        layout.set_text_cells(Some(crate::svg_text::text_cells(self.this.clone())));
        *self.layout.borrow_mut() = layout;
    }

    /// Browser-owned sandbox policy. Explicit inspector/Realm evaluation is
    /// unaffected; parser, dynamic-script and timer checks belong to the embedder.
    pub fn set_scripting_disabled(&self, disabled: bool) {
        self.scripting_disabled.set(disabled);
        self.note_document_scripting();
    }
    /// HTML "scripting is enabled" for the page's document: a page is a
    /// browsing context, so its document has it unless the sandbox forbids
    /// scripts. Kept on the document for the fragment parser and serializer
    /// (`noscript`), next to what the document's parser is told.
    fn note_document_scripting(&self) {
        let _ = self.dom.borrow_mut().set_document_scripting(self.document(), !self.scripting_disabled());
    }
    pub fn scripting_disabled(&self) -> bool {
        self.scripting_disabled.get()
    }
    /// Browser-owned sandbox policy: the sandboxed auxiliary navigation browsing context flag
    /// (no `allow-popups`): `window.open` creates no window.
    pub fn set_popups_sandboxed(&self, sandboxed: bool) {
        self.popups_sandboxed.set(sandboxed);
    }
    pub fn popups_sandboxed(&self) -> bool {
        self.popups_sandboxed.get()
    }
    /// Browser-owned sandbox policy: the sandboxed navigation browsing context flag.
    pub fn set_navigation_sandboxed(&self, sandboxed: bool) {
        self.navigation_sandboxed.set(sandboxed);
    }
    pub fn navigation_sandboxed(&self) -> bool {
        self.navigation_sandboxed.get()
    }
    /// Browser-owned sandbox policy: the sandboxed `document.domain` browsing context flag.
    pub fn set_document_domain_sandboxed(&self, sandboxed: bool) {
        self.document_domain_sandboxed.set(sandboxed);
    }
    pub fn document_domain_sandboxed(&self) -> bool {
        self.document_domain_sandboxed.get()
    }
    pub fn set_document_domain(&self, domain: String) {
        *self.document_domain.borrow().borrow_mut() = Some(domain);
    }
    pub fn document_domain(&self) -> Option<String> {
        self.document_domain.borrow().borrow().clone()
    }
    /// Aliases `self`'s `document.domain` cell to `creator`'s (HTML origin aliasing).
    pub fn share_document_domain(&self, creator: &PageDom) {
        *self.document_domain.borrow_mut() = Rc::clone(&creator.document_domain.borrow());
    }
    pub fn set_origin_keyed(&self, keyed: bool) {
        self.origin_keyed.set(keyed);
    }
    pub fn origin_keyed(&self) -> bool {
        self.origin_keyed.get()
    }
    pub fn set_notifications_denied_by_ancestors(&self, denied: bool) {
        self.notifications_denied_by_ancestors.set(denied);
    }
    pub fn notifications_denied_by_ancestors(&self) -> bool {
        self.notifications_denied_by_ancestors.get()
            || self.hooks().is_some_and(|h| !h.autofocus_same_origin_ancestors())
    }
    pub fn same_object_id(&self) -> u64 {
        let id = self.same_object_id.get();
        if id == 0 { self.id } else { id }
    }
    pub fn set_same_object_id(&self, id: u64) {
        self.same_object_id.set(id);
    }
    pub fn set_adopted_into(&self, target: &Rc<PageDom>) {
        *self.adopted_into.borrow_mut() = Rc::downgrade(target);
    }
    pub fn active_page(self: &Rc<Self>) -> Rc<Self> {
        let mut cur = self.clone();
        loop {
            let next = cur.adopted_into.borrow().upgrade();
            match next {
                Some(next) if !Rc::ptr_eq(&cur, &next) => cur = next,
                _ => break,
            }
        }
        cur
    }
    /// Browser-owned sandbox policy: the sandboxed forms browsing context flag.
    pub fn set_storage_access_sandboxed(&self, sandboxed: bool) {
        self.storage_access_sandboxed.set(sandboxed);
    }
    pub fn storage_access_sandboxed(&self) -> bool {
        self.storage_access_sandboxed.get()
    }
    /// Browser-owned sandbox policy: the sandboxed presentation browsing context flag.
    pub fn set_presentation_sandboxed(&self, sandboxed: bool) {
        self.presentation_sandboxed.set(sandboxed);
    }
    pub fn presentation_sandboxed(&self) -> bool {
        self.presentation_sandboxed.get()
    }
    pub fn set_automatic_features_sandboxed(&self, sandboxed: bool) {
        self.automatic_features_sandboxed.set(sandboxed);
    }
    pub fn automatic_features_sandboxed(&self) -> bool {
        self.automatic_features_sandboxed.get()
    }
    pub fn set_forms_sandboxed(&self, sandboxed: bool) {
        self.forms_sandboxed.set(sandboxed);
    }
    pub fn forms_sandboxed(&self) -> bool {
        self.forms_sandboxed.get()
    }
    /// Browser-owned sandbox policy: the document's origin is opaque (its
    /// realm's origin is "null") whatever its URL. Set before the context
    /// services, which may already make the document a service worker client.
    pub fn set_opaque_origin(&self, opaque: bool) {
        self.opaque_origin.set(opaque);
    }
    /// A sandboxed document's precursor origin (serialized; `None`: none known): CSP's `'self'`
    /// matches it while the document's own origin is opaque.
    pub fn set_csp_precursor_origin(&self, origin: Option<String>) {
        *self.csp_precursor_origin.borrow_mut() = origin;
    }
    pub(crate) fn csp_precursor_origin(&self) -> Option<String> {
        self.csp_precursor_origin.borrow().clone()
    }
    /// The document shown has these `Connection-Allowlist` headers (`None`: none): its own
    /// response's, or a local-scheme document's inherited from its creator. Every request the
    /// document, and a worker that inherits them, makes is checked against them.
    pub fn set_connection_allowlist(&self, policy: Option<std::sync::Arc<pyro_net::connection_allowlist::ConnectionPolicy>>) {
        *self.connection_allowlist.borrow_mut() = policy.map(|p| (self.document(), p));
    }
    /// The `Connection-Allowlist` of the document shown, if it has one.
    pub fn connection_allowlist(&self) -> Option<std::sync::Arc<pyro_net::connection_allowlist::ConnectionPolicy>> {
        let held = self.connection_allowlist.borrow();
        let (doc, policy) = held.as_ref()?;
        (*doc == self.document()).then(|| policy.clone())
    }
    /// The document shown has this Integrity Policy (`None`: none): its own response's, or a
    /// local-scheme document's inherited from its creator.
    pub fn set_integrity_policy(&self, policy: Option<std::sync::Arc<crate::integrity_policy::IntegrityPolicy>>) {
        *self.integrity_policy.borrow_mut() = policy.map(|p| (self.document(), p));
    }
    /// The Integrity Policy of the document shown, if it has one.
    pub fn integrity_policy(&self) -> Option<std::sync::Arc<crate::integrity_policy::IntegrityPolicy>> {
        let held = self.integrity_policy.borrow();
        let (doc, policy) = held.as_ref()?;
        (*doc == self.document()).then(|| policy.clone())
    }
    pub fn set_cookie_context(&self, key: Option<String>, site: pyro_net::cookies::SiteContext) {
        *self.cookie_partition_key.borrow_mut() = key;
        self.cookie_site_context.set(site);
    }

    /// A document's site for cookies is opaque if any ancestor is cross-site,
    /// even when this document itself matches the top-level site.
    pub fn cookie_site_context(&self) -> pyro_net::cookies::SiteContext {
        self.cookie_site_context.get()
    }

    pub fn cookie_partition_key(&self) -> Option<String> {
        self.cookie_partition_key.borrow().clone()
    }

    pub fn has_opaque_origin(&self) -> bool {
        self.opaque_origin.get()
    }

    /// The serialized origin of this document as the initiator of a navigation it starts ("null" when it
    /// is opaque): the incumbent document's, never one derived from a referrer (which an opaque or
    /// referrer-less document does not have).
    pub fn navigation_initiator_origin(&self) -> String {
        if self.has_opaque_origin() {
            return "null".into();
        }
        crate::storage::document_origin(self).unwrap_or_else(|| "null".into())
    }

    /// Records whether the classic script at `url` was last fetched CORS-cross-origin (`muted`):
    /// an exception thrown from such a script is reported with muted errors
    /// (`lifecycle::report_exception`); a CORS-same-origin fetch of the URL unmutes it.
    pub fn set_script_errors_muted(&self, url: &str, muted: bool) {
        self.fetched_scripts.borrow_mut().insert(url.to_owned());
        let mut scripts = self.muted_scripts.borrow_mut();
        if muted {
            scripts.insert(url.to_owned());
        } else {
            scripts.remove(url);
        }
    }

    /// Whether exceptions from the script at `url` are reported with muted errors. The engine names an
    /// exception's script by its URL without the query and fragment, so a muted script is found by
    /// that name too: a script with a query string is muted whatever the exception calls it, and a
    /// script that shares its name with a muted one (another query) is muted as well, never the other
    /// way round.
    pub fn has_muted_scripts(&self) -> bool {
        !self.muted_scripts.borrow().is_empty()
    }

    pub fn script_errors_muted(&self, url: &str) -> bool {
        let muted = self.muted_scripts.borrow();
        if muted.contains(url) {
            return true;
        }
        let bare = |u: &str| u.split(['?', '#']).next().unwrap_or(u).to_owned();
        let name = bare(url);
        muted.iter().any(|m| bare(m) == name)
    }

    /// Exact URL match in `muted_scripts` (without stripping query strings): used when deciding
    /// whether a classic script's base URL for `import()` is sanitized.
    pub fn script_url_muted_exact(&self, url: &str) -> bool {
        self.muted_scripts.borrow().contains(url)
    }

    pub fn set_muted_script_redirect(&self, final_url: &str, request_url: &str) {
        self.muted_script_pre_redirects.borrow_mut().insert(final_url.to_owned(), request_url.to_owned());
    }

    pub fn muted_script_redirect(&self, url: &str) -> Option<String> {
        self.muted_script_pre_redirects.borrow().get(url).cloned()
    }

    /// Registers a synthetic `https://opaque.invalid/pyro-sanitized/<n>` eval URL for a muted
    /// cross-origin classic script so relative `import()` has a null base URL while CSP / Trusted
    /// Types reports can still resolve the real `sourceFile`.
    pub fn register_sanitized_script_url(&self, real_url: &str) -> String {
        let mut map = self.sanitized_script_urls.borrow_mut();
        let key = format!("https://opaque.invalid/pyro-sanitized/{}", map.len());
        map.insert(key.clone(), real_url.to_owned());
        drop(map);
        self.set_script_errors_muted(&key, true);
        key
    }

    /// Resolves a synthetic `https://opaque.invalid/pyro-sanitized/<n>` eval URL back to the real
    /// script URL for CSP / Trusted Types violation reporting.
    pub fn resolve_sanitized_script_url(&self, url: &str) -> Option<String> {
        self.sanitized_script_urls.borrow().get(url).cloned()
    }

    /// The document's `Document-Policy: js-profiling` is in effect (JS Self-Profiling: a `Profiler` may be
    /// constructed). It only lets the document ask: nothing is started for it until a `Profiler` is constructed.
    pub fn set_js_profiling(&self, allowed: bool) {
        self.js_profiling.set(allowed);
        if allowed {
            pyro_js::sampling_profiler_prepare_on_thread();
        }
    }

    /// Installs the committed document's `Document-Policy` and `Document-Policy-Report-Only` headers.
    pub fn set_document_policy(&self, enforced: Option<&str>, report_only: Option<&str>) {
        self.document_policy.borrow_mut().set(enforced, report_only);
    }

    /// Whether this document fetched the classic script at `url` itself.
    pub(crate) fn script_fetched(&self, url: &str) -> bool {
        self.fetched_scripts.borrow().contains(url)
    }

    /// Records the query-and-fragment-stripped URL of a script executed in this document, and
    /// retains the latest non-muted full URL (with query/fragment) for stack frame attribution.
    pub fn note_executed_script(&self, url: &str) {
        let bare = url.split(['?', '#']).next().unwrap_or(url);
        if !bare.is_empty() {
            let mut set = self.executed_scripts.borrow_mut();
            if !set.contains(bare) {
                set.insert(bare.to_owned());
            }
            drop(set);
            if !self.script_url_muted_exact(url) {
                let mut full = self.executed_full_script_urls.borrow_mut();
                if url == bare {
                    full.remove(bare);
                } else {
                    full.insert(bare.to_owned(), url.to_owned());
                }
            }
        }
    }

    /// Resolves a bare stack-frame script URL back to the latest non-muted full script URL (with
    /// query/fragment) executed in this document, if any.
    pub fn resolve_full_script_url(&self, raw_url: &str) -> Option<String> {
        let bare = raw_url.split(['?', '#']).next().unwrap_or(raw_url);
        self.executed_full_script_urls.borrow().get(bare).cloned()
    }

    /// Whether `base` (already stripped of query and fragment) matches this document's URL or any
    /// script URL executed in it.
    pub fn matches_script_url_base(&self, base: &str) -> bool {
        let doc = self.document_url();
        let doc_bare = doc.split(['?', '#']).next().unwrap_or(&doc);
        doc_bare == base || self.executed_scripts.borrow().contains(base)
    }

    pub(crate) fn js_profiling_allowed(&self) -> bool {
        self.js_profiling.get()
    }

    /// Automation activation (a CDP evaluation ran with `userGesture`): media may then play
    /// unmuted, but the DOM-visible sticky activation (`navigator.userActivation.hasBeenActive`)
    /// stays as it was, as in Chrome, where the gesture is a scoped `UserGestureIndicator` only.
    pub fn notify_user_activation(&self) {
        self.automation_activation.set(true);
        for peer in self.hooks().map(|h| h.activation_peers()).unwrap_or_default() {
            peer.automation_activation.set(true);
        }
    }
    /// CDP reports an evaluation with userGesture as a gesture source when
    /// that evaluation opens a window. Keep automation separate from trusted
    /// input used by navigation and the DOM user-activation APIs.
    pub fn with_debugger_gesture<R>(&self, run: impl FnOnce() -> R) -> R {
        struct Restore<'a>(&'a Cell<bool>, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) { self.0.set(self.1); }
        }

        self.notify_user_activation();
        let _restore = Restore(&self.debugger_gesture, self.debugger_gesture.replace(true));
        run()
    }

    pub fn window_open_user_gesture(&self) -> bool {
        self.has_transient_activation() || self.debugger_gesture.get()
    }

    /// Sticky activation for the autoplay policy: real input or an automation gesture.
    pub fn has_sticky_activation(&self) -> bool {
        self.sticky_activation.get() || self.automation_activation.get()
    }

    /// HTML "sticky activation" as the DOM sees it (`navigator.userActivation.hasBeenActive`):
    /// trusted input only.
    pub fn has_dom_sticky_activation(&self) -> bool {
        self.sticky_activation.get()
    }

    /// HTML § 7.4.2.2: preserve sticky user activation across a same-origin navigation
    /// while leaving transient activation unset.
    pub fn inherit_sticky_activation(&self) {
        self.sticky_activation.set(true);
    }

    /// HTML "completely finish loading": `load` and `pageshow` are done.
    pub fn set_completely_loaded(&self) {
        self.completely_loaded.set(true);
    }
    /// A frame counts as completely loaded for its container's `load` handler, but not yet while its own
    /// `pageshow` handlers run: a navigation they start still replaces the entry (see `lifecycle::finish_load`).
    pub fn unset_completely_loaded(&self) {
        self.completely_loaded.set(false);
    }
    /// Whether this document has completely finished loading.
    pub fn is_completely_loaded(&self) -> bool {
        self.completely_loaded.get()
    }
    /// A navigation this document starts now replaces its own entry: HTML
    /// has `location` and form submissions do so while the document is not
    /// completely loaded and the user has not interacted with it (a script
    /// that redirects while the page loads leaves no entry to go back to).
    pub fn navigates_by_replacing(&self) -> bool {
        !self.completely_loaded.get() && !self.has_transient_activation()
    }
    /// HTML "activation notification" for trusted input (a key or pointer
    /// press): sticky activation, and transient activation for the next
    /// five seconds (Chrome's duration). A CDP evaluation's `userGesture`
    /// is sticky only: automation clients poll with it while a page loads.
    /// The activation reaches the document's ancestors and same-origin descendants too
    /// ([`PageHooks::activation_peers`]): a parent may use the activation of an input in its child.
    pub(crate) fn notify_input_activation(&self) {
        let now = Some(std::time::Instant::now());
        self.sticky_activation.set(true);
        self.input_activation.set(now);
        // Bounce Tracking Mitigations: the top-level site now has the user's interaction.
        crate::bounce_tracking::input_activated(self);
        // History-action activation of the close watcher manager (`close_watcher.rs`).
        self.popover.watchers.activate();
        let peers = self.hooks().map(|h| h.activation_peers()).unwrap_or_default();
        for peer in &peers {
            peer.sticky_activation.set(true);
            peer.input_activation.set(now);
            peer.popover.watchers.activate();
        }
        // A Picture-in-Picture window and its opener share their user activation: an activation of one
        // (or of a frame in it) reaches the other's top-level document, and a window's frames too.
        let linked = self.pip_peer.borrow().upgrade().into_iter().chain(peers.iter().filter_map(|p| p.pip_peer.borrow().upgrade()));
        for target in linked.collect::<Vec<_>>() {
            let mut reached = vec![target.clone()];
            if target.is_document_pip() {
                reached.extend(target.hooks().map(|h| h.activation_peers()).unwrap_or_default());
            }
            for doc in reached {
                doc.sticky_activation.set(true);
                doc.input_activation.set(now);
                doc.popover.watchers.activate();
            }
        }
    }
    /// HTML "transient activation": trusted input within the last five seconds.
    pub fn has_transient_activation(&self) -> bool {
        self.input_activation.get().is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(5))
    }
    /// Grants a short-lived delegated fullscreen capability token received via `postMessage`.
    pub fn grant_delegated_fullscreen(&self) {
        self.delegated_fullscreen.set(Some(std::time::Instant::now()));
    }
    /// Whether a delegated fullscreen capability token is currently active (1s TTL).
    pub fn has_delegated_fullscreen(&self) -> bool {
        self.delegated_fullscreen.get().is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
    }
    /// Consumes the delegated fullscreen capability token.
    pub fn consume_delegated_fullscreen(&self) {
        self.delegated_fullscreen.set(None);
    }
    /// Grants a short-lived delegated payment capability token received via `postMessage`.
    pub fn grant_delegated_payment(&self) {
        self.delegated_payment.set(Some(std::time::Instant::now()));
    }
    /// Whether a delegated payment capability token is currently active (1s TTL).
    pub fn has_delegated_payment(&self) -> bool {
        self.delegated_payment.get().is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
    }
    /// Consumes the delegated payment capability token.
    pub fn consume_delegated_payment(&self) {
        self.delegated_payment.set(None);
    }
    /// HTML "consume user activation": the transient activation ends (sticky activation stays), in
    /// every document of the top-level frame tree ([`PageHooks::frame_tree`]), so that another
    /// frame cannot spend the same activation again.
    pub fn consume_transient_activation(&self) {
        self.input_activation.set(None);
        let tree = self.hooks().map(|h| h.frame_tree()).unwrap_or_default();
        for other in &tree {
            other.input_activation.set(None);
        }
        // Consumed in a Picture-in-Picture window, it is consumed in its opener's frame tree, and the other
        // way round.
        let linked = self.pip_peer.borrow().upgrade().into_iter().chain(tree.iter().filter_map(|p| p.pip_peer.borrow().upgrade()));
        for target in linked.collect::<Vec<_>>() {
            target.input_activation.set(None);
            for other in target.hooks().map(|h| h.frame_tree()).unwrap_or_default() {
                other.input_activation.set(None);
            }
        }
    }

    /// The number of the latest navigation of the document's own frame that
    /// was started: HTML's "ongoing navigation" of the navigable, as far as
    /// navigations that have not begun to load go. Every way to navigate the
    /// frame takes a new number when it is asked for (`location`, a followed
    /// link, `window.open` on the frame, a planned form submission, and
    /// `document.open()`, which stops loading), and the task that then
    /// navigates does so only while its number is still the latest: of the
    /// navigations started before any of them began, the last one wins.
    pub fn navigation_started(&self) -> u64 {
        self.navigation_started.get()
    }
    /// HTML "iframe load event steps" for this (child) document: `fire` fires its container's
    /// `load` with the "iframe load in progress" flag set, unless a `document.open()` during an
    /// earlier one muted it.
    pub fn run_iframe_load(&self, fire: impl FnOnce()) {
        if self.mute_iframe_load.get() {
            return;
        }
        let outer = self.iframe_load_in_progress.replace(true);
        fire();
        self.iframe_load_in_progress.set(outer);
    }

    /// HTML document open steps: an open while the container's `load` for this document is
    /// being fired mutes the next one.
    pub fn set_parser_aborted(&self, aborted: bool) {
        self.parser_aborted.set(aborted);
    }

    pub fn is_parser_aborted(&self) -> bool {
        self.parser_aborted.get()
    }

    pub fn note_document_opened_for_iframe_load(&self) {
        if self.iframe_load_in_progress.get() {
            self.mute_iframe_load.set(true);
        }
    }

    /// Takes a new [`PageDom::navigation_started`] number: what was started
    /// before and has not begun is superseded.
    pub fn note_navigation_started(&self) -> u64 {
        let n = self.navigation_started.get().wrapping_add(1);
        self.navigation_started.set(n);
        n
    }

    /// HTML "plan to navigate" for a submitted form: a task navigates, and
    /// a later submission of the same form before it runs takes its place.
    /// A submission that navigates the document's own frame is that frame's
    /// latest navigation from now on ([`PageDom::navigation_started`]): it
    /// supersedes those started before it, and one started before its task
    /// runs supersedes it.
    pub(crate) fn plan_form_navigation(self: &Rc<Self>, form: NodeId, request: NavigationRequest, fired_event: bool) {
        // Only a submission that asks this frame for another document: see `navigate`.
        let started = self.starts_document_navigation(&request).then(|| self.note_navigation_started());
        let seq = self.planned_navigation_seq.get().wrapping_add(1);
        self.planned_navigation_seq.set(seq);
        {
            // HTML "plan to navigate" replaces the form's planned navigation. As in Chrome, a
            // submission that went through the submit algorithm (`fired_event`: a submit button,
            // `requestSubmit()`) replaces all of the form's, whatever their targets (WPT
            // form-double-submit: the default action's navigation to another frame supersedes
            // an earlier `submit()`'s), while `submit()` replaces those to its own target: one
            // form submitted to several frames in a row navigates all of them (WPT
            // form-double-submit-multiple-targets), and each `_blank` opens a window of its own.
            let target = planned_target(request.target.as_deref());
            let mut planned = self.planned_navigations.borrow_mut();
            if fired_event {
                planned.retain(|(f, _, _)| *f != form);
            } else if target.as_deref() != Some("_blank") {
                planned.retain(|(f, t, _)| *f != form || *t != target);
            }
            planned.push((form, target, seq));
        }
        if self.scripting_disabled() && is_javascript_url(&request.url) {
            return;
        }
        let own_frame = request.target.as_deref().is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("_self"));
        let page = Rc::downgrade(self);
        // Asked when the navigation's task runs: this is still the form's
        // planned navigation and the frame's latest one.
        let proceed: Rc<dyn Fn() -> bool> = Rc::new(move || {
            let Some(page) = page.upgrade() else { return false };
            let current = {
                let mut planned = page.planned_navigations.borrow_mut();
                let current = planned.iter().any(|(f, _, s)| (*f, *s) == (form, seq));
                planned.retain(|(f, _, s)| (*f, *s) != (form, seq));
                current
            };
            let proceed = current && !page.is_disposed() && started.is_none_or(|n| n == page.navigation_started());
            if proceed && own_frame {
                page.navigation_requests.set(page.navigation_requests.get().wrapping_add(1));
            }
            proceed
        });
        let Some(hooks) = self.hooks() else { return };
        // The embedder's navigation queue keeps the submission in the order
        // of the frame's other navigations and traversals; without one, a
        // task of the page navigates.
        if let Some(request) = hooks.navigate_planned(request, proceed.clone()) {
            let page = Rc::downgrade(self);
            self.post_task(Box::new(move || {
                if proceed() {
                    if let Some(hooks) = page.upgrade().and_then(|page| page.hooks()) {
                        hooks.navigate(request);
                    }
                }
            }));
        }
    }

    /// Flush after parser/native mutation before entering page script. Native
    /// binding callbacks call this automatically after releasing their borrows.
    /// Reentrant mutations are drained by the outer flush; a held DOM borrow
    /// defers work until the next safe point.
    pub fn flush_iframe_events(&self) {
        self.flush_mutation_events(None);
    }

    pub(crate) fn flush_mutation_events(&self, callback: Option<&pyro_js::Scope<'_>>) {
        use pyro_dom::iframe::IframeChange;
        if self.dom.try_borrow().is_ok_and(|dom| dom.has_resource_events()) {
            let initiator = callback.and_then(|s| crate::resource_timing::current_initiator_url(Some(s)));
            if let Ok(mut dom) = self.dom.try_borrow_mut() {
                dom.attribute_pending_resource_events(initiator.as_deref());
            }
        }
        if self.dom.try_borrow().is_ok_and(|dom| dom.has_changed_popovers()) {
            if let Some(page) = self.this.upgrade() {
                let changed = self.dom.borrow_mut().take_changed_popovers(self.document());
                for el in changed {
                    let hide = || {
                        let _ = crate::popover::hide_showing_popover(&page, el, true, true, false, None);
                        crate::popover::detach_pending_toggle(&page, el);
                    };
                    // beforetoggle runs script synchronously. A setter in that listener
                    // must complete its own attribute change steps before returning.
                    if let Some(scope) = callback {
                        scope.realm().reenter_native_callback_hook(hide);
                    } else {
                        hide();
                    }
                }
            }
        }
        // Fullscreen removing steps: elements a removal took out of fullscreen.
        if self.dom.try_borrow().is_ok_and(|dom| dom.has_removed_fullscreen()) {
            if let Some(page) = self.this.upgrade() {
                let removed = self.dom.borrow_mut().take_removed_fullscreen(self.document());
                crate::fullscreen::removed(&page, removed);
            }
        }
        // Pointer Lock: a lock target a mutation took out of the document releases the lock.
        if self.pointer_lock.try_borrow().is_ok_and(|state| state.held()) {
            if let Some(page) = self.this.upgrade() {
                crate::pointer_lock::check_removed(&page);
            }
        }
        // `<details>` toggles pyro-dom queued: one empty check otherwise.
        if self.dom.try_borrow().is_ok_and(|d| d.has_details_toggles()) {
            if let Some(this) = self.this.upgrade() {
                crate::popover::flush_details_toggles(&this);
            }
        }
        // `<dialog>` `open` attribute removals pyro-dom recorded.
        if self.dom.try_borrow().is_ok_and(|d| d.has_closed_dialogs()) {
            if let Some(this) = self.this.upgrade() {
                let closed = self.dom.borrow_mut().take_closed_dialogs(self.document());
                for el in closed {
                    crate::popover::dialog_open_removed(&this, el);
                }
            }
        }
        crate::media::flush(self, &self.this);
        // Synchronously register/remove `<script type="webbundle">` rules so a `fetch()` in the
        // same JS turn right after `append()`/`remove()` sees the updated bundle set immediately.
        // Synchronously snapshot `blob:` URLs on connected `<link rel=preload|modulepreload|prefetch>`
        // elements before a subsequent `URL.revokeObjectURL` in the same JS turn clears them.
        if self.dom.try_borrow().is_ok_and(|d| d.has_resource_events()) {
            let preload_pending = self.dom.borrow().peek_preload_events(self.document());
            for (node, removed) in preload_pending {
                if removed {
                    self.preload_blobs.borrow_mut().retain(|(n, _), _| *n != node);
                    continue;
                }
                let href = {
                    let dom = self.dom.borrow();
                    if !dom.is_connected(node).unwrap_or(false) {
                        None
                    } else {
                        let rel = dom.get_attribute(node, "rel").ok().flatten().unwrap_or_default();
                        let relevant = rel.split_ascii_whitespace().any(|t| {
                            t.eq_ignore_ascii_case("preload")
                                || t.eq_ignore_ascii_case("modulepreload")
                                || t.eq_ignore_ascii_case("prefetch")
                        });
                        relevant
                            .then(|| dom.get_attribute(node, "href").ok().flatten().map(|h| crate::html::resolve_url(&dom, node, h.trim())))
                            .flatten()
                    }
                };
                if let Some(resolved) = href.filter(|u| u.starts_with("blob:")) {
                    if let Some(entry) = self.blob_url(&resolved) {
                        let mut blobs = self.preload_blobs.borrow_mut();
                        if blobs.len() < 128 {
                            blobs.insert((node, resolved), entry);
                        }
                    }
                }
            }
            let pending = self.dom.borrow().peek_web_bundle_events(self.document());
            if !pending.is_empty() {
                let base_str = self
                    .dom
                    .borrow()
                    .document_base_url(self.document())
                    .ok()
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.document_url());
                let base_url = pyro_net::Url::parse(&base_str)
                    .unwrap_or_else(|_| pyro_net::Url::parse("about:blank").expect("about:blank"));
                for (node, removed) in pending {
                    let entry_id = (u64::from(node.generation()) << 32) | u64::from(node.index());
                    if removed {
                        if let Some(store) = self.web_bundles() {
                            store.remove(entry_id);
                        }
                    } else {
                        let info = self.dom.borrow().script_info(node).ok();
                        if let Some(info) = info.filter(|i| i.kind == pyro_dom::script::ScriptKind::WebBundle && i.src.is_none()) {
                            if self.dom.borrow().is_connected(node).unwrap_or(false) {
                                if let Ok(rule) = pyro_net::web_bundle::parse_rule(&info.inline_text, &base_url) {
                                    self.web_bundles_or_init().register(entry_id, rule);
                                }
                            }
                        }
                    }
                }
            }
        }
        if self.dom.try_borrow().is_ok_and(|d| d.has_pending_image_events()) {
            let pending = self.dom.borrow().peek_image_events();
            let mut cache = self.pending_image_csp.borrow_mut();
            let mut snapshot: Option<Option<std::sync::Arc<pyro_net::csp::PolicyList>>> = None;
            for (node, seq) in pending {
                if cache.get(&node).is_some_and(|(s, _)| *s == seq) {
                    continue;
                }
                let policy = snapshot.get_or_insert_with(|| {
                    self.this.upgrade().and_then(|p| crate::csp::policy_list(&p))
                });
                cache.insert(node, (seq, policy.clone()));
            }
        }
        if self.dom.try_borrow().is_ok_and(|d| d.has_pending_resource_hook()) {
            if let Ok(mut dom) = self.dom.try_borrow_mut() {
                dom.clear_pending_resource_hook();
            }
        }
        if self.is_disposed() || self.flushing_iframes.replace(true) {
            return;
        }
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _reset = Reset(&self.flushing_iframes);
        loop {
            let events = {
                let Ok(mut dom) = self.dom.try_borrow_mut() else { return };
                let events = dom.take_iframe_events(self.document());
                if !events.is_empty() {
                    dom.begin_selectedcontent_flush();
                }
                events
            };
            if events.is_empty() {
                break;
            }
            if let Some(url) = callback.and_then(|s| crate::resource_timing::current_initiator_url(Some(s))) {
                if let Ok(mut dom) = self.dom.try_borrow_mut() {
                    for event in &events {
                        if matches!(event.change, IframeChange::Connected | IframeChange::AttributeChanged(_)) {
                            dom.set_resource_initiator(event.node, &url);
                        }
                    }
                }
            }
            struct Pins<'a> {
                page: &'a PageDom,
                events: Vec<pyro_dom::iframe::IframeEvent>,
            }
            impl Drop for Pins<'_> {
                fn drop(&mut self) {
                    let mut dom = self.page.dom.borrow_mut();
                    dom.clear_selectedcontent_filled_in_flush();
                    for event in &self.events {
                        dom.release(event.node);
                    }
                }
            }
            let pins = Pins { page: self, events };
            for event in &pins.events {
                if self.is_disposed() {
                    return;
                }
                let Some(hooks) = self.hooks() else { continue };
                let connected = {
                    let dom = self.dom.borrow();
                    dom.is_connected(event.node).unwrap_or(false)
                        && dom.node_document(event.node).ok() == Some(self.document())
                };
                match event.change {
                    IframeChange::Connected if connected => {
                        let new = self.connected_iframes.borrow_mut().insert(event.node);
                        if new {
                            hooks.iframe_connected(event.node);
                        }
                    }
                    IframeChange::Disconnected | IframeChange::DisconnectedInPatch => {
                        let removed = self.connected_iframes.borrow_mut().remove(&event.node);
                        if removed {
                            if event.change == IframeChange::DisconnectedInPatch {
                                crate::custom::with_dynamic_markup_guard(self, || hooks.iframe_disconnected(event.node));
                            } else {
                                hooks.iframe_disconnected(event.node);
                            }
                        }
                    }
                    IframeChange::ObjectDisconnected => {
                        let removed = self.connected_iframes.borrow_mut().remove(&event.node);
                        if removed {
                            hooks.object_disconnected(event.node);
                        }
                    }
                    IframeChange::AttributeChanged(attribute) if connected => {
                        hooks.iframe_attribute_changed(event.node, attribute);
                    }
                    IframeChange::Script if connected => {
                        // Page script may run: the DOM calls it makes flush
                        // their own post-connection steps before returning.
                        self.flushing_iframes.set(false);
                        hooks.script_connected(event.node);
                        self.flushing_iframes.set(true);
                    }
                    IframeChange::BaseUri if connected => {
                        if let Some(page) = self.this.upgrade() {
                            crate::csp::resolve_base_uri(&page);
                        }
                    }
                    IframeChange::Meta if connected => {
                        if self.dom.borrow_mut().process_meta_post_insertion(event.node) {
                            self.layout.borrow_mut().style_mut().invalidate_preferred_sheets();
                        }
                    }
                    IframeChange::Policy if connected => {
                        if let Some(page) = self.this.upgrade() {
                            crate::trusted_types::policy_added(&page);
                        }
                    }
                    IframeChange::PermissionElement if connected => {
                        if let Some(page) = self.this.upgrade() {
                            crate::html::permission_element_connected(&page, event.node);
                        }
                    }
                    IframeChange::WebMcpDirty => {
                        if let Some(page) = self.this.upgrade() {
                            crate::webmcp::note_declarative_dirty(&page, event.node);
                        }
                    }
                    IframeChange::WebMcpFormRemoved => {
                        if let Some(page) = self.this.upgrade() {
                            crate::webmcp::on_declarative_form_removed(&page, event.node);
                        }
                    }
                    IframeChange::SelectedContent if connected => {
                        let queued = {
                            let mut dom = self.dom.borrow_mut();
                            dom.selectedcontent_post_connection(event.node);
                            dom.has_custom_reactions()
                        };
                        if queued {
                            if let Some(page) = self.this.upgrade() {
                                crate::custom::run_reactions(&page);
                            }
                        }
                    }
                    IframeChange::Option if connected => {
                        let queued = {
                            let mut dom = self.dom.borrow_mut();
                            dom.option_post_connection(event.node);
                            dom.has_custom_reactions()
                        };
                        if queued {
                            if let Some(page) = self.this.upgrade() {
                                crate::custom::run_reactions(&page);
                            }
                        }
                    }
                    IframeChange::RemoveTemplate => {
                        let parent = self.dom.borrow().parent(event.node).ok().flatten();
                        if let Some(parent) = parent {
                            let _ = self.dom.borrow_mut().remove_child(parent, event.node);
                        }
                    }
                    _ => (),
                }
            }
        }
    }

    /// Emulated viewport (CDP Emulation.setDeviceMetricsOverride etc.).
    /// A `mobile` one lays the document out in the layout viewport its
    /// viewport `<meta>` asks for (see [`PageDom::layout`]).
    pub fn set_viewport(&self, viewport: pyro_dom::media::Viewport) {
        *self.base_viewport.borrow_mut() = Some(viewport.clone());
        let mut effective = viewport;
        self.preference_overrides.borrow().apply_to(&mut effective);
        self.apply_effective_viewport(effective);
    }

    pub(crate) fn base_viewport(&self) -> pyro_dom::media::Viewport {
        if let Some(vp) = self.base_viewport.borrow().as_ref() {
            return vp.clone();
        }
        self.layout.borrow().device_viewport().clone()
    }

    pub(crate) fn apply_preference_overrides(&self) {
        let mut effective = self.base_viewport();
        if self.base_viewport.borrow().is_none() {
            *self.base_viewport.borrow_mut() = Some(effective.clone());
        }
        self.preference_overrides.borrow().apply_to(&mut effective);
        self.apply_effective_viewport(effective);
    }

    fn apply_effective_viewport(&self, viewport: pyro_dom::media::Viewport) {
        self.mobile.set(viewport.viewport_meta.unwrap_or(viewport.mobile));
        let mut layout = self.layout.borrow_mut();
        layout.set_viewport(viewport);
        if self.mobile.get() {
            match self.dom.try_borrow() {
                Ok(dom) => {
                    self.viewport_meta_seen.set(Some(dom.viewport_meta_version()));
                    layout.set_viewport_meta(dom.viewport_meta(self.document()).cloned());
                }
                // The next `layout()` takes it.
                Err(_) => self.viewport_meta_seen.set(None),
            }
        }
    }
    /// The layout viewport: what media queries and layout see.
    pub fn viewport(&self) -> pyro_dom::media::Viewport {
        self.layout().viewport().clone()
    }
    /// The viewport as emulated (`screen`, `outerWidth`): unlike
    /// [`PageDom::viewport`], the device's size under mobile emulation.
    pub fn device_viewport(&self) -> pyro_dom::media::Viewport {
        self.layout().device_viewport().clone()
    }

    /// pyro: starts the web font fetches of the geometry engine when the sheets declare web
    /// fonts (`Layout::start_font_loads`), at `DOMContentLoaded` and `load`.
    pub fn start_font_loads(&self) {
        let Some(layout) = self.try_layout() else { return };
        if let Ok(dom) = self.dom.try_borrow() {
            layout.start_font_loads(&dom);
        }
    }

    /// pyro: the layout engine's state of the document's request for the font at `url`
    /// (`FontFace.status`): `Some(true)` loaded, `Some(false)` loading (asked for, answer not in).
    /// pyro: `modifiers` are those of the `url()` naming it: another request for the URL has
    /// another outcome.
    pub fn font_url_state(&self, url: &str, modifiers: &pyro_dom::font_face::FontRequestModifiers) -> Option<bool> {
        match self.font_url_status(url, modifiers)? {
            "loaded" => Some(true),
            "loading" => Some(false),
            _ => None,
        }
    }

    /// pyro: [`Self::font_url_state`] as `FontFace.status` says it: `"loaded"`, `"loading"`, or
    /// `"error"` for a font its layout asked for and could not get (a failed fetch or integrity
    /// check, a CORS refusal), as Chrome reports a face it tried to load; `None` when not asked.
    pub fn font_url_status(&self, url: &str, modifiers: &pyro_dom::font_face::FontRequestModifiers) -> Option<&'static str> {
        match self.try_layout()?.font_load(url, modifiers.crossorigin.as_deref(), modifiers.integrity.as_deref())? {
            pyro_dom::geometry::FontLoad::Loaded => Some("loaded"),
            pyro_dom::geometry::FontLoad::Loading => Some("loading"),
            pyro_dom::geometry::FontLoad::Failed => Some("error"),
            pyro_dom::geometry::FontLoad::NotAsked => None,
        }
    }

    /// pyro: the realm's `FontFaceSet` faces changed: canvas text draws with `faces`.
    pub(crate) fn set_canvas_faces(&self, faces: Vec<pyro_canvas::text::WebFace>) {
        let mut slot = self.canvas_faces.borrow_mut();
        slot.0 += 1;
        slot.1 = Rc::new(faces);
    }

    /// pyro: the realm's `FontFaceSet` faces for canvas text and their generation.
    pub(crate) fn canvas_faces(&self) -> (u64, Rc<Vec<pyro_canvas::text::WebFace>>) {
        let slot = self.canvas_faces.borrow();
        (slot.0, slot.1.clone())
    }

    /// pyro: the web faces canvas text drew with for `key`, or the ones `make` gives (kept).
    pub(crate) fn canvas_face_cache(
        &self,
        key: u64,
        make: impl FnOnce() -> Vec<pyro_canvas::text::WebFace>,
    ) -> Rc<Vec<pyro_canvas::text::WebFace>> {
        if let Some((k, faces)) = &*self.canvas_face_cache.borrow() {
            if *k == key {
                return faces.clone();
            }
        }
        let faces = Rc::new(make());
        *self.canvas_face_cache.borrow_mut() = Some((key, faces.clone()));
        faces
    }

    /// pyro: the bytes of the document's font at `url` once the layout engine loaded them (canvas
    /// text draws with the document's web fonts).
    pub fn font_url_bytes(
        &self,
        url: &str,
        modifiers: &pyro_dom::font_face::FontRequestModifiers,
    ) -> Option<std::sync::Arc<Vec<u8>>> {
        self.try_layout()?.font_bytes(url, modifiers.crossorigin.as_deref(), modifiers.integrity.as_deref())
    }

    /// The `@font-face` rules of the document's sheets: its CSS-connected `FontFace`s, in order
    /// (sheets in shadow trees left out, as in Chromium).
    pub fn css_font_faces(&self) -> Rc<Vec<pyro_dom::font_face::CssFace>> {
        self.sync_frame_viewport();
        self.sync_viewport_meta();
        self.resolve_inline_styles();
        crate::layout_worklet::install_active_host(self);
        if let Ok(dom) = self.dom.try_borrow() {
            let needs_discovery = self.layout.try_borrow().is_ok_and(|l| {
                let style = l.style();
                dom.pending_style_nodes().any(|n| !style.has_sheet(n))
            });
            if needs_discovery {
                if let Ok(mut layout) = self.layout.try_borrow_mut() {
                    layout.style_mut().discover_style_elements(&dom);
                }
            }
        }
        let Ok(dom) = self.dom.try_borrow() else { return Rc::default() };
        let tree_ver = dom.tree_version();
        if self.css_font_faces_tree_version.get() != tree_ver {
            if let Ok(mut layout_mut) = self.layout.try_borrow_mut() {
                layout_mut.style_mut().discover_style_elements(&dom);
                self.css_font_faces_tree_version.set(tree_ver);
            }
        }
        let Ok(layout) = self.layout.try_borrow() else { return Rc::default() };
        let style = layout.style();
        let key = style.author_sheets_key(&dom);
        if let Some((k, faces)) = &*self.css_font_faces.borrow() {
            if *k == key {
                return faces.clone();
            }
        }
        let doc = self.document();
        let base = dom.document_base_url(doc).ok().map(str::to_owned).unwrap_or_default();
        let mut faces = Vec::new();
        style.for_each_author_sheet_owned(&dom, &mut |owner, text| {
            let Some(owner) = owner else { return };
            if dom.root_node(owner, false).is_ok_and(|root| root != doc) {
                return;
            }
            // pyro: the sheet's own base (a redirected link's final URL): `StyleEngine::sheet_base_url`.
            let sheet_base = style.sheet_base_url(&dom, owner, &base).unwrap_or_else(|| base.clone());
            pyro_dom::font_face::css_faces(text, &sheet_base, &mut faces);
        });
        let faces = Rc::new(faces);
        *self.css_font_faces.borrow_mut() = Some((key, faces.clone()));
        faces
    }

    /// The `@font-face` rules of the faces scripts added to `document.fonts`.
    pub(crate) fn set_script_fonts(&self, css: Option<Rc<str>>) {
        self.layout.borrow_mut().style_mut().set_script_fonts(css);
    }

    /// Whether web fonts delay the document's load event, as font loads do in Chromium: a
    /// `FontFace` load in flight or a face the layout engine is fetching for the document's
    /// styles (by the document's request for it, asked for and not answered: a request its
    /// layout made is recorded as loading before any check reads it). At most 10 s from the
    /// document's navigation (its creation), as for CSS images, so a font that never answers
    /// cannot hold `load` back for good.
    pub fn fonts_delay_load(&self) -> bool {
        // A face of the document's sheets delays the load event only once text uses its family:
        // Chromium starts a face's load when layout first needs it, while the layout engine here
        // fetches every `@font-face` source when the sheet arrives.
        // Checked at every microtask checkpoint while loading: from the last completed layout,
        // never running layout (a sync per checkpoint pinned a core on script-heavy pages).
        let pending = self.font_loads.get() > 0 || (self.fonts_pending_as_laid_out() && self.used_face_loading());
        if !pending {
            return false;
        }
        self.created.elapsed() < std::time::Duration::from_secs(10)
    }

    /// pyro: whether the document's CSS images (backgrounds, masks, border and list images,
    /// shapes) still delay its `load` event, as in Chrome, whose style resolution starts their
    /// fetches before `load`. Called once every other blocker of `load` is clear: the first call
    /// lays the document out once (which starts those fetches through the document's network);
    /// then `load` waits while one is in flight, at most 10 s from that layout.
    /// pyro: Chrome has no cap: a CSS image delays load until it finishes or fails. The 10 s,
    /// counted from the document's navigation (its creation), are pyro's own safety limit, so an
    /// image that never answers cannot hold `load` back for good.
    pub fn css_images_delay_load(&self) -> bool {
        if self.load_layout_since.get().is_none() {
            self.load_layout_since.set(Some(std::time::Instant::now()));
            // (Style changes the scripts made start their transitions: tracked first.)
            crate::animation_events::track_before_layout(self);
        }
        // pyro: laid out again whenever the document or its style changed since the gate's last
        // pass (a rule or element using a stalled image removed, a `replaceSync()` on an adopted
        // sheet): what it still references, by request, is what load waits for.
        self.sync_frame_resources();
        let pending = self.try_layout().is_some_and(|layout| layout.images_pending_as_laid_out());
        pending && self.created.elapsed() < std::time::Duration::from_secs(10)
    }

    fn has_layout_dependent_images(&self, dom: &Dom) -> bool {
        let images = self.images.borrow();
        if images.is_empty() {
            return false;
        }
        let has_auto = |el: NodeId| {
            dom.get_attribute(el, "sizes")
                .ok()
                .flatten()
                .is_some_and(|s| s.split(',').next().is_some_and(|f| f.trim().eq_ignore_ascii_case("auto")))
        };
        images.keys().any(|&id| {
            if !dom.is_alive(id) {
                return false;
            }
            dom.get_attribute(id, "loading")
                .ok()
                .flatten()
                .is_some_and(|l| l.eq_ignore_ascii_case("lazy"))
                || has_auto(id)
                || dom.parent(id).ok().flatten().is_some_and(|p| {
                    dom.element(p).is_ok_and(|e| &*e.name.local == "picture")
                        && dom.children(p).is_ok_and(|mut kids| {
                            kids.any(|k| {
                                dom.element(k).is_ok_and(|e| &*e.name.local == "source") && has_auto(k)
                            })
                        })
                })
        })
    }

    /// Whether the document may reference CSS images, `@font-face` fonts, or
    /// CSS transitions/animations that require an eager pre-load layout pass.
    /// When `false`, skipping `synced_geometry_source` avoids instantiating
    /// Blitz/Stylo/Parley on pages that never query layout or take screenshots.
    /// Whether the document may reference CSS images, `@font-face` fonts, or
    /// CSS transitions/animations that require an eager pre-load layout pass.
    /// When `false`, skipping `synced_geometry_source` avoids instantiating
    /// Blitz/Stylo/Parley on pages that never query layout or take screenshots.
    fn may_have_layout_resources(&self, dom: &Dom, layout: &pyro_dom::layout::Layout) -> bool {
        if self.font_loads.get() > 0
            || dom.inline_url_seen()
            || dom.inline_transitions_seen()
            || layout.images_pending_as_laid_out()
            || !self.images.borrow().is_empty()
        {
            return true;
        }
        let style = layout.style();
        if style.engine_current(dom) || style.track_style_changes() {
            return true;
        }
        if !self.css_font_faces().is_empty() {
            return true;
        }
        fn sheet_has_resource(css: &str) -> bool {
            let b = css.as_bytes();
            let mut i = 0;
            while i + 4 <= b.len() {
                if (b[i].eq_ignore_ascii_case(&b'u') && b[i..i + 4].eq_ignore_ascii_case(b"url("))
                    || (i + 6 <= b.len() && b[i].eq_ignore_ascii_case(&b's') && (b[i..i + 6].eq_ignore_ascii_case(b"sticky") || (i + 7 <= b.len() && b[i..i + 7].eq_ignore_ascii_case(b"scroll-"))))
                    || (i + 10 <= b.len() && b[i].eq_ignore_ascii_case(&b'i') && b[i..i + 10].eq_ignore_ascii_case(b"image-set("))
                    || (i + 7 <= b.len() && b[i] == b'@' && (b[i..i + 7].eq_ignore_ascii_case(b"@import") || (i + 10 <= b.len() && b[i..i + 10].eq_ignore_ascii_case(b"@font-face"))))
                    || (i + 10 <= b.len() && b[i].eq_ignore_ascii_case(&b't') && b[i..i + 10].eq_ignore_ascii_case(b"transition"))
                {
                    return true;
                }
                i += 1;
            }
            false
        }
        let mut found = false;
        style.for_each_author_sheet(dom, &mut |css| {
            if !found && sheet_has_resource(css) {
                found = true;
            }
        });
        if !found {
            style.for_each_scoped_author_sheet(dom, &mut |_scope, css| {
                if !found && sheet_has_resource(css) {
                    found = true;
                }
            });
        }
        found
    }

    /// Starts layout-dependent resource requests when a rendering opportunity observes changed styles.
    pub fn sync_frame_resources(&self) {
        self.sync_responsive_frames();
        if self.try_layout().is_none() {
            let needs = self.dom.try_borrow().is_ok_and(|dom| dom.inline_url_seen())
                || !self.images.borrow().is_empty();
            if needs {
                drop(self.layout());
            }
        }
        if let (Ok(dom), Some(layout)) = (self.dom.try_borrow(), self.try_layout()) {
            let stamp = { let s = layout.style().observation_stamp(&dom); (s.0, s.1) };
            if stamp != self.load_layout_version.get() || self.load_layout_version.get() == (0, 0) {
                if self.may_have_layout_resources(&dom, &layout) {
                    layout.synced_geometry_source(&dom);
                }
                self.load_layout_version.set(stamp);
            }
        }
    }

    /// Coalesces post-load layout-dependent resource discovery onto the next
    /// rendering frame instead of forcing a synchronous style+layout pass after
    /// every DOM-mutating task (`run_animation_frame` calls `sync_frame_resources`).
    fn schedule_frame_resources(&self) {
        let Some(hooks) = self.hooks() else {
            self.sync_frame_resources();
            return;
        };
        let needs_frame = if let (Ok(dom), Some(layout)) = (self.dom.try_borrow(), self.try_layout()) {
            let stamp = { let s = layout.style().observation_stamp(&dom); (s.0, s.1) };
            if stamp == self.load_layout_version.get() && self.load_layout_version.get() != (0, 0) {
                false
            } else if layout.style().engine_current(&dom) {
                // Layout is already synced with the current DOM/styles (e.g. script read
                // geometry or computed style during the task); no frame needed.
                self.load_layout_version.set(stamp);
                false
            } else if self.may_have_layout_resources(&dom, &layout) {
                true
            } else {
                self.load_layout_version.set(stamp);
                false
            }
        } else {
            self.dom.try_borrow().is_ok_and(|dom| dom.inline_url_seen())
                || !self.images.borrow().is_empty()
        };
        if needs_frame {
            hooks.request_animation_frame();
        }
    }

    /// Whether a face of the document's sheets that the layout engine is still fetching has a
    /// family some element's `font-family` names.
    fn used_face_loading(&self) -> bool {
        let faces = self.css_font_faces();
        let loading: Vec<String> = faces
            .iter()
            .filter(|face| {
                face.sources.iter().any(|source| match source {
                    pyro_dom::font_face::FontSource::Url(url, _, modifiers) => self.font_url_state(url, modifiers) == Some(false),
                    pyro_dom::font_face::FontSource::Local(_) => false,
                })
            })
            .map(|face| face.family.to_lowercase())
            .collect();
        if loading.is_empty() {
            return false;
        }
        let Some(layout) = self.try_layout() else { return false };
        let Ok(dom) = self.dom.try_borrow() else { return false };
        let version = dom.version_raw();
        if let Some((v, used)) = &*self.used_font_families.borrow() {
            if *v == version {
                return loading.iter().any(|family| used.contains(family));
            }
        }
        // The families as of the last completed layout: walking every element's computed style
        // while the layout is stale would run it (this is asked at every checkpoint). None
        // collected yet: no face delays the load.
        if !layout.style().engine_current(&dom) {
            return self.used_font_families.borrow().as_ref().is_some_and(|(_, used)| loading.iter().any(|family| used.contains(family)));
        }
        let mut used = std::collections::HashSet::new();
        let mut last_families = String::new();
        let mut scratch = String::new();
        if let Ok(nodes) = dom.descendants(self.document()) {
            for id in nodes {
                if dom.element(id).is_err() {
                    continue;
                }
                if let Some(families) = layout.style().computed_value(&dom, id, "font-family") {
                    if families == last_families {
                        continue;
                    }
                    last_families.clear();
                    last_families.push_str(&families);
                    for family in families.split(',') {
                        let trimmed = family.trim().trim_matches(['"', '\'']);
                        scratch.clear();
                        if trimmed.is_ascii() {
                            scratch.push_str(trimmed);
                            scratch.make_ascii_lowercase();
                        } else {
                            for ch in trimmed.chars() {
                                for lc in ch.to_lowercase() {
                                    scratch.push(lc);
                                }
                            }
                        }
                        if !used.contains(scratch.as_str()) {
                            used.insert(scratch.clone());
                        }
                    }
                }
            }
        }
        let hit = loading.iter().any(|family| used.contains(family));
        *self.used_font_families.borrow_mut() = Some((version, used));
        hit
    }

    /// [`pyro_dom::layout::Layout::fonts_pending_as_laid_out`].
    pub fn fonts_pending_as_laid_out(&self) -> bool {
        let Some(layout) = self.try_layout() else { return false };
        let Ok(dom) = self.dom.try_borrow() else { return false };
        layout.fonts_pending_as_laid_out(&dom)
    }

    /// pyro: whether web fonts are still loading (`document.fonts`).
    pub fn fonts_pending(&self) -> bool {
        let Some(layout) = self.try_layout() else { return false };
        let Ok(dom) = self.dom.try_borrow() else { return false };
        layout.fonts_pending(&dom)
    }

    /// Under mobile emulation, lays the document out first: the window and
    /// the page scale follow the document's width (Chrome lays out to answer
    /// them too). Nothing otherwise.
    pub fn sync_mobile_layout(&self) {
        if !self.mobile.get() {
            return;
        }
        let Some(layout) = self.try_layout() else { return };
        if let Ok(dom) = self.dom.try_borrow() {
            layout.synced_geometry_source(&dom);
        }
    }

    /// Under mobile emulation: takes the document's viewport `<meta>` when it
    /// changed since (Blink processes one when it is inserted or its `name`
    /// or `content` changes), and queues `resize` (window, visual viewport,
    /// media query lists) for what that changed, unless the document was not
    /// laid out yet and is still loading (Chrome's resize events wait for its
    /// first layout; the end of parsing takes the parser's tags).
    fn sync_viewport_meta(&self) {
        if !self.mobile.get() {
            return;
        }
        let Ok(dom) = self.dom.try_borrow() else { return };
        let version = dom.viewport_meta_version();
        if self.viewport_meta_seen.get() == Some(version) {
            return;
        }
        let meta = dom.viewport_meta(self.document()).cloned();
        drop(dom);
        // A query already holding the layout keeps the old viewport; the
        // next one takes the new.
        let Ok(mut layout) = self.layout.try_borrow_mut() else { return };
        self.viewport_meta_seen.set(Some(version));
        let before = layout.viewport_metrics();
        let laid_out = layout.has_laid_out();
        layout.set_viewport_meta(meta);
        let changed = layout.viewport_metrics() != before;
        drop(layout);
        if !changed || (!laid_out && self.ready_state(self.document()) == "loading") || self.hooks().is_none() {
            return;
        }
        if self.meta_resize_from.get().is_none() {
            self.meta_resize_from.set(Some(before));
            let page = self.this.clone();
            self.post_task(Box::new(move || {
                if let Some(page) = page.upgrade() {
                    page.fire_viewport_meta_resize();
                }
            }));
        }
    }

    /// pyro: lays the document out and notes whether the viewport's classic scrollbars appeared,
    /// vanished or changed size since the last note: the visual viewport is the layout viewport
    /// less them, so its `resize` is due (Chromium fires it when layout changes the scrollbars;
    /// WPT visual-viewport `viewport-scrollbars-cause-resize`). Under mobile emulation the viewport
    /// `<meta>` steps own the visual viewport's resizes.
    pub(crate) fn note_visual_viewport(&self) {
        if self.mobile.get() {
            return;
        }
        let Some(layout) = self.try_layout() else { return };
        let Ok(dom) = self.dom.try_borrow() else { return };
        layout.synced_geometry_source(&dom);
        let now = layout.viewport_gutter_totals();
        if self.visual_gutters.replace(now) != now {
            self.visual_resize_due.set(true);
        }
    }

    /// pyro: the resize steps of a rendering update for the visual viewport: its `resize` when its
    /// scrollbars changed ([`PageDom::note_visual_viewport`]). The gutters are noted even when no
    /// `visualViewport` target exists yet.
    pub fn fire_visual_viewport_resize(self: &Rc<Self>) {
        if self.is_disposed() || self.mobile.get() {
            return;
        }
        let targets = self.viewport_targets(crate::window::ViewportTarget::VisualViewport);
        // The scrollbar gutters are tracked every frame, listener or not: a listener added later
        // must not see the gutters laid out before it as a change (no spurious `resize`). Without
        // a listener nothing forces a first layout for it.
        if targets.is_empty() && !self.try_layout().is_some_and(|l| l.has_laid_out()) {
            return;
        }
        self.note_visual_viewport();
        if !self.visual_resize_due.replace(false) || targets.is_empty() {
            return;
        }
        for target in targets {
            let event =
                crate::event::EventCore::trusted(self, crate::event::EventInterface::Event, "resize", false, false);
            crate::target::fire(self, target, &event);
        }
    }

    /// The `resize` events of a viewport `<meta>` change: the window's if
    /// the layout viewport or the window changed size, the visual
    /// viewport's if its size or scale changed, then the media query lists
    /// whose `matches` flipped.
    fn fire_viewport_meta_resize(self: &Rc<Self>) {
        let Some(before) = self.meta_resize_from.take() else { return };
        if self.is_disposed() {
            return;
        }
        self.sync_mobile_layout();
        let Some(now) = self.try_layout().map(|l| l.viewport_metrics()) else { return };
        if now.window_resized(&before) {
            if let Some(window) = self.window_target() {
                let event =
                    crate::event::EventCore::trusted(self, crate::event::EventInterface::Event, "resize", false, false);
                crate::target::fire(self, window, &event);
            }
        }
        if now.visual_resized(&before) {
            for target in self.viewport_targets(crate::window::ViewportTarget::VisualViewport) {
                let event =
                    crate::event::EventCore::trusted(self, crate::event::EventInterface::Event, "resize", false, false);
                crate::target::fire(self, target, &event);
            }
        }
        for (target, query, matches) in self.media_query_changes() {
            self.fire_media_query_change(target, &query, matches);
        }
    }

    /// pyro: the browser's update of this document's responsively embedded frames' content sizes
    /// ([`PageDom::sync_responsive_frames`]); `None`: it has none to update.
    pub fn set_responsive_frames_source(&self, source: Option<ResponsiveFramesSource>) {
        *self.responsive_frames.borrow_mut() = source;
    }

    /// pyro: brings the content sizes of the responsively embedded documents this document's iframes
    /// show up to date (css-sizing-4 `frame-sizing`), so the layout a script reads next (an iframe's
    /// `offsetHeight`, a ResizeObserver's gather) sizes those iframes from their content as the
    /// renderer does. Called with no borrow of the DOM store held; a nested call (the update lays the
    /// child documents out) does nothing.
    pub fn sync_responsive_frames(&self) {
        let Some(source) = self.responsive_frames.borrow().clone() else { return };
        if self.responsive_frames_running.replace(true) {
            return;
        }
        source();
        self.responsive_frames_running.set(false);
    }

    /// Whether this document is a child frame's (its frame has a parent document).
    pub(crate) fn is_child_frame(&self) -> bool {
        self.frame_viewport.borrow().is_some()
    }

    /// Sizes this child frame's viewport from its iframe (see
    /// [`PageDom::layout`]); `None` for a top document.
    pub fn set_frame_viewport_source(&self, source: Option<FrameViewportSource>) {
        *self.frame_viewport.borrow_mut() = source;
    }

    /// The document's layout, after a child frame's viewport is brought up
    /// to its iframe's content box (which lays the parent out when it
    /// changed since), and a mobile top document's to its viewport `<meta>`.
    /// Other top documents pay two empty checks.
    pub fn layout(&self) -> std::cell::Ref<'_, pyro_dom::layout::Layout> {
        self.sync_frame_viewport();
        self.sync_frame_margins();
        self.sync_viewport_meta();
        self.resolve_inline_styles();
        crate::layout_worklet::install_active_host(self);
        self.layout.borrow()
    }

    /// Syncs the container `<iframe>`/`<frame>` `marginwidth`/`marginheight` pixel lengths onto
    /// this document before styles are queried (HTML § 15.3.1).
    fn sync_frame_margins(&self) {
        if !self.is_nested_frame() {
            return;
        }
        let Some(hooks) = self.hooks() else { return };
        let margins = hooks.frame_margins();
        let scrolling_disabled = hooks.frame_scrolling_disabled();
        if let Ok(mut dom) = self.dom.try_borrow_mut() {
            dom.set_frame_margins(self.document(), margins);
            dom.set_frame_scrolling_disabled(self.document(), scrolling_disabled);
        }
    }

    pub(crate) fn queue_dirty_style_sheet(&self, owner: NodeId) {
        self.dirty_style_sheets.borrow_mut().push(owner);
        self.has_dirty_cssom_sheets.set(true);
    }

    pub(crate) fn queue_dirty_constructed_sheet(&self, sheet: std::rc::Weak<crate::css::Constructed>) {
        self.dirty_constructed_sheets.borrow_mut().push(sheet);
        self.has_dirty_cssom_sheets.set(true);
    }

    /// Flushes deferred CSSOM rule edits into `StyleEngine` once per layout/render sync.
    pub(crate) fn flush_dirty_cssom_sheets(&self) {
        if !self.has_dirty_cssom_sheets.get() {
            return;
        }
        if self.layout.try_borrow_mut().is_err() || self.dom.try_borrow().is_err() {
            return;
        }
        self.has_dirty_cssom_sheets.set(false);
        crate::css::flush_dirty_sheets(self);
    }

    /// pyro: runs the inline style CSP checks that wait ([`crate::csp::resolve_inline_styles`])
    /// before styles are read; one `RefCell` check when none waits (any page without a policy).
    pub(crate) fn resolve_inline_styles(&self) {
        self.flush_dirty_cssom_sheets();
        self.apply_cached_stylesheets();
        if !self.dom.try_borrow().is_ok_and(|d| d.has_pending_style_checks() || d.has_pending_base_checks()) {
            return;
        }
        if let Some(page) = self.this.upgrade() {
            crate::csp::resolve_inline_styles(&page);
        }
    }

    /// Flushes layout once when `<body>` carries a `background` attribute so the renderer discovers
    /// and fetches the legacy background image even in unrendered headless frames.
    fn flush_body_background(&self) {
        let bg = {
            let dom = self.dom.borrow();
            dom.body(self.document()).ok().flatten().and_then(|body| {
                dom.get_attribute(body, "background")
                    .ok()
                    .flatten()
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| (body, v.to_owned()))
            })
        };
        if let Some((body, val)) = bg {
            if self.flushed_body_bg.borrow().as_ref() != Some(&(body, val.clone())) {
                *self.flushed_body_bg.borrow_mut() = Some((body, val));
                let _ = self.layout().bounding_client_rect(&self.dom.borrow(), body);
            }
        }
    }

    fn apply_cached_stylesheets(&self) {
        if self.cached_stylesheets.borrow().is_empty()
            || self.dom.try_borrow_mut().is_err()
            || self.layout.try_borrow_mut().is_err()
        {
            return;
        }
        let links = {
            let Ok(dom) = self.dom.try_borrow() else { return };
            dom.pending_stylesheet_links(self.document())
        };
        if links.is_empty() {
            return;
        }
        let mut to_apply: Vec<(NodeId, String, String, String, Option<String>)> = Vec::new();
        {
            let Ok(dom) = self.dom.try_borrow() else { return };
            let Ok(layout) = self.layout.try_borrow() else { return };
            let cache = self.cached_stylesheets.borrow();
            for link in links {
                if layout.style().has_sheet(link) {
                    continue;
                }
                let attr = |name| dom.get_attribute(link, name).ok().flatten();
                let enabled = attr("rel").is_some_and(|r| {
                    let has = |tok: &str| r.split_ascii_whitespace().any(|v| v.eq_ignore_ascii_case(tok));
                    has("stylesheet") && (!has("alternate") || attr("title").is_some_and(|t| !t.is_empty()))
                }) && !dom.has_attribute(link, "disabled").unwrap_or(false)
                    && attr("crossorigin").is_none()
                    && attr("integrity").is_none()
                    && attr("type").is_none_or(|v| v.is_empty() || v.eq_ignore_ascii_case("text/css"));
                if !enabled {
                    continue;
                }
                let Some(href) = attr("href").filter(|v| !v.trim().is_empty()) else { continue };
                let shown = crate::html::resolve_url(&dom, link, href);
                let Ok(parsed) = url::Url::parse(&shown) else { continue };
                if let Some((final_url, text, policy)) = cache.get(parsed.as_str()) {
                    to_apply.push((link, shown, final_url.clone(), text.clone(), policy.clone()));
                }
            }
        }
        for (link, shown, final_url, text, policy) in to_apply {
            self.set_sheet_href(link, Some(&shown));
            self.set_sheet_response(link, true);
            self.set_stylesheet_response(link, &final_url, &text, policy.as_deref());
        }
    }

    /// [`PageDom::layout`] without panicking while the layout is borrowed
    /// mutably.
    pub fn try_layout(&self) -> Option<std::cell::Ref<'_, pyro_dom::layout::Layout>> {
        self.sync_frame_viewport();
        self.sync_viewport_meta();
        self.resolve_inline_styles();
        crate::layout_worklet::install_active_host(self);
        self.layout.try_borrow().ok()
    }

    /// Returns whether this page has an active CSS Layout API worklet realm.
    pub fn has_layout_worklet(&self) -> bool {
        self.layout_worklet.borrow().is_some()
    }

    /// Re-reads a child frame's viewport (see [`PageDom::layout`]). A
    /// changed size after the first queues one `resize` task for the
    /// child's window, as Chrome fires it after the layout that resized the
    /// iframe.
    pub fn sync_frame_viewport(&self) {
        let Some(source) = self.frame_viewport.borrow().clone() else { return };
        let Some(viewport) = source() else { return };
        let old = match self.layout.try_borrow() {
            Ok(l) if *l.viewport() == viewport => return,
            Ok(l) => (l.viewport().width, l.viewport().height, l.viewport().device_scale_factor),
            Err(_) => return,
        };
        // A query already holding the layout keeps the old size; the next
        // one picks it up.
        let Ok(mut layout) = self.layout.try_borrow_mut() else { return };
        layout.set_viewport(viewport.clone());
        drop(layout);
        let resized = self.frame_sized.replace(true) && old != (viewport.width, viewport.height, viewport.device_scale_factor);
        if resized && !self.frame_resize_queued.replace(true) {
            PENDING_FRAME_RESIZES.with(|p| p.borrow_mut().push(self.this.clone()));
            if let Some(page) = self.this.upgrade() {
                page.request_rendering_update();
            }
        }
    }

    /// HTML "run the resize steps" (Step 8) of a rendering update for the child frames resized
    /// since the last one: fires `resize` now, deferring media query `change` events to Step 10
    /// ([`PageDom::run_pending_media_queries`]) so Step 9 scroll events run in between.
    pub fn run_pending_frame_resizes() {
        let pending = PENDING_FRAME_RESIZES.with(|p| std::mem::take(&mut *p.borrow_mut()));
        for page in pending.into_iter().filter_map(|p| p.upgrade()) {
            if page.frame_resize_queued.replace(false) {
                page.fire_frame_resize_only();
                PENDING_MEDIA_QUERIES.with(|m| m.borrow_mut().push(Rc::downgrade(&page)));
            }
        }
    }

    /// HTML "evaluate media queries and report changes" (Step 10) of a rendering update,
    /// after Step 9 scroll steps and before Step 11 animations.
    pub fn run_pending_media_queries() {
        let pending = PENDING_MEDIA_QUERIES.with(|p| std::mem::take(&mut *p.borrow_mut()));
        for page in pending.into_iter().filter_map(|p| p.upgrade()) {
            if !page.is_disposed() {
                for (target, query, matches) in page.media_query_changes() {
                    page.fire_media_query_change(target, &query, matches);
                }
            }
        }
    }

    fn fire_frame_resize_only(self: &Rc<Self>) {
        if self.is_disposed() {
            return;
        }
        if let Some(window) = self.window_target() {
            let event =
                crate::event::EventCore::trusted(self, crate::event::EventInterface::Event, "resize", false, false);
            crate::target::fire(self, window, &event);
        }
        for target in self.viewport_targets(crate::window::ViewportTarget::VisualViewport) {
            let event =
                crate::event::EventCore::trusted(self, crate::event::EventInterface::Event, "resize", false, false);
            crate::target::fire(self, target, &event);
        }
    }

    /// After a task: a document whose visual viewport has a listener lays out and notes whether
    /// its classic scrollbars changed; a change queues the `resize` as a task, so a frame with no
    /// animation frame callback of its own (an iframe whose script ran from its parent) fires it
    /// too (Chromium queues it at the layout that changed the scrollbars; WPT visual-viewport
    /// `viewport-scrollbars-cause-resize-in-iframe`). The rendering update's steps fire it first
    /// when they come before the task.
    fn visual_viewport_after_task(self: &Rc<Self>) {
        if self.is_disposed() || self.mobile.get() || self.viewport_targets(crate::window::ViewportTarget::VisualViewport).is_empty() {
            return;
        }
        self.note_visual_viewport();
        if !self.visual_resize_due.get() || self.visual_resize_queued.replace(true) {
            return;
        }
        let page = self.this.clone();
        self.post_task(Box::new(move || {
            if let Some(page) = page.upgrade() {
                page.visual_resize_queued.set(false);
                page.fire_visual_viewport_resize();
            }
        }));
    }

    /// After a task: a child frame whose window listens for events re-reads
    /// its iframe's box, so a parent restyle fires `resize` without a read
    /// in the child. At most every max(16 ms, twice the re-read's cost), as
    /// ResizeObserver gathers; top documents and windows without listeners
    /// return at once.
    fn frame_resize_after_task(self: &Rc<Self>) {
        if !self.frame_sized.get() {
            return;
        }
        let Some(window) = self.window_target() else { return };
        if !self.dom.try_borrow().is_ok_and(|d| d.has_listeners(window)) {
            return;
        }
        let now = std::time::Instant::now();
        if let Some(next) = self.frame_resize_next.get().filter(|&n| n > now) {
            if !self.frame_resize_wake.replace(true) {
                let page = self.this.clone();
                self.post_delayed_task(
                    next - now,
                    Box::new(move || {
                        if let Some(page) = page.upgrade() {
                            page.frame_resize_wake.set(false);
                            page.frame_resize_after_task();
                        }
                    }),
                );
            }
            return;
        }
        self.sync_frame_viewport();
        let cost = now.elapsed();
        self.frame_resize_next
            .set(Some(std::time::Instant::now() + (cost * 2).max(std::time::Duration::from_millis(16))));
    }

    /// Applies a resource event to the style engine (`<style>` text and
    /// stylesheet removal). Linked stylesheet bodies are supplied with
    /// `set_stylesheet_text` once fetched.
    pub fn apply_style_event(&self, ev: &pyro_dom::script::ResourceEvent) {
        use pyro_dom::script::{ResourceKind, ResourceReason};
        // pyro: a `<style>` CSP blocks registers with no rules (`StyleEngine` asks the DOM).
        self.resolve_inline_styles();
        let mut layout = self.layout.borrow_mut();
        let style = layout.style_mut();
        match (ev.kind, ev.reason) {
            (ResourceKind::StyleText | ResourceKind::Stylesheet, ResourceReason::Removed) => {
                style.remove_sheet(ev.node);
            }
            (ResourceKind::StyleText, _) if !self.sheet_models.borrow().get(&ev.node).is_some_and(|m| m.edited()) => {
                style.add_sheet(ev.node, pyro_dom::style::SheetSource::StyleElement);
            }
            _ => {}
        }
    }

    /// Text of a fetched `<link rel=stylesheet>`.
    pub fn set_stylesheet_text(&self, link: NodeId, text: &str) {
        self.layout.borrow_mut().style_mut().set_sheet_text(link, text);
    }
    pub(crate) fn set_edited_style_element(&self, owner: NodeId, text: String, generation: u32) {
        self.layout.borrow_mut().style_mut().add_sheet(owner, pyro_dom::style::SheetSource::EditedStyleElement { text, generation });
    }

    /// pyro: reserves `link`'s cascade slot for the response it now loads (empty, of no URL yet).
    pub fn reserve_stylesheet(&self, link: NodeId) {
        let mut layout = self.layout.borrow_mut();
        layout.style_mut().set_sheet_url(link, None);
        layout.style_mut().set_sheet_text(link, "");
    }
    pub fn cache_stylesheet(&self, url: &str, final_url: &str, text: &str, policy: Option<&str>) {
        self.cached_stylesheets
            .borrow_mut()
            .insert(url.to_owned(), (final_url.to_owned(), text.to_owned(), policy.map(str::to_owned)));
    }

    /// pyro: [`Self::set_stylesheet_text`] of the response at `url` (after redirects), which the
    /// sheet's URLs resolve against, in layout and in the renderer.
    /// pyro: `policy`, its `Referrer-Policy`, goes on the link in render snapshots (an engine
    /// attribute), where the renderer takes it for the sheet's own requests.
    pub fn set_stylesheet_response(&self, link: NodeId, url: &str, text: &str, policy: Option<&str>) {
        self.dom.borrow_mut().note_preferred_link_sheet(link);
        self.dom.borrow_mut().set_sheet_policy(link, policy);
        // (Its tainting goes with its text to the renderer, `Dom::sheet_key`.)
        let opaque = !self.sheet_response(link).origin_clean;
        self.dom.borrow_mut().set_sheet_tainting(link, opaque);
        let mut layout = self.layout.borrow_mut();
        layout.style_mut().set_sheet_url(link, Some(url));
        layout.style_mut().set_sheet_text(link, text);
    }
    pub fn current_script(&self) -> Option<NodeId> {
        self.current_script.get()
    }
    pub fn set_executing_classic_script(&self, script: NodeId) {
        let dom = self.dom.borrow();
        let in_shadow = dom.root_node(script, false).and_then(|root| dom.is_shadow_root(root)).unwrap_or(false);
        self.current_script.set((!in_shadow).then_some(script));
        self.current_script_document.set(dom.node_document(script).ok());
    }

    pub fn set_current_script(&self, script: Option<NodeId>) {
        self.current_script.set(script);
        let document = script.and_then(|s| self.dom.borrow().node_document(s).ok());
        self.current_script_document.set(document);
    }

    /// `document.currentScript` of `document`: the script running for it, none for another
    /// document of the page (one a script was moved to).
    pub fn current_script_of(&self, document: NodeId) -> Option<NodeId> {
        self.current_script.get().filter(|_| self.current_script_document.get().is_none_or(|d| d == document))
    }

    /// Lends the network parser for one script it reached: the script's
    /// `document.write`s parse at the insertion point.
    pub fn lend_network_parser(&self, mut parser: pyro_dom::parse::DocumentParser) {
        parser.open_insertion_point();
        *self.network_parser.borrow_mut() = Some(parser);
        self.network_parser_lent.set(true);
        self.script_nesting.set(self.script_nesting.get() + 1);
    }

    /// Ends `lend_network_parser` after the script. Once the parser is back
    /// the loader blocks on written scripts itself (`take_written_scripts`).
    pub fn reclaim_network_parser(&self) -> Option<pyro_dom::parse::DocumentParser> {
        self.script_nesting.set(self.script_nesting.get() - 1);
        self.network_parser_lent.set(false);
        self.written_pending.set(None);
        let mut parser = self.network_parser.borrow_mut().take()?;
        parser.close_insertion_point();
        Some(parser)
    }

    /// The written parser-blocking script tokenizing waits for.
    pub fn written_script_pending(&self) -> Option<NodeId> {
        self.written_pending.get()
    }

    /// External and module scripts reached in written markup, in order.
    pub fn take_written_scripts(&self) -> Vec<NodeId> {
        std::mem::take(&mut *self.written_scripts.borrow_mut())
    }

    /// Runs `f` as an external or module script: `document.write` without an
    /// insertion point is ignored meanwhile.
    pub fn with_destructive_writes_ignored<R>(&self, f: impl FnOnce() -> R) -> R {
        self.ignore_destructive_writes.set(self.ignore_destructive_writes.get() + 1);
        let result = f();
        self.ignore_destructive_writes.set(self.ignore_destructive_writes.get() - 1);
        result
    }

    /// Allocates the Window event-target key for `document`.
    pub fn create_window_target(&self, document: NodeId) -> TargetKey {
        let mut dom = self.dom.borrow_mut();
        let key = dom.new_target_key();
        dom.set_document_window(document, Some(key));
        self.window_keys.borrow_mut().push((document, key));
        key
    }

    /// The Window event-target key created by `create_window_target`.
    /// The live `visualViewport` (or `screen.orientation`) targets, one per
    /// realm that has used it: the embedder fires `resize` (`change`) on each.
    pub fn viewport_targets(&self, kind: crate::window::ViewportTarget) -> Vec<TargetKey> {
        self.viewport_targets.borrow().iter().filter(|(k, _)| *k == kind).map(|(_, t)| *t).collect()
    }

    /// Re-evaluates every live `MediaQueryList` against the current viewport:
    /// the targets whose `matches` flipped, with the query text and the new
    /// value, for the embedder to fire `change` at (`fire_media_query_change`).
    pub fn media_query_changes(&self) -> Vec<(TargetKey, String, bool)> {
        if self.media_queries.borrow().is_empty() {
            return Vec::new();
        }
        let dom = self.dom.borrow();
        let layout = self.layout();
        layout.style().sync_page_color_scheme(&dom);
        let mut out = Vec::new();
        for entry in self.media_queries.borrow().iter() {
            let now = layout.style().matches_media_list(&entry.query);
            if entry.last.replace(now) != now {
                out.push((entry.target, entry.media.clone(), now));
            }
        }
        out
    }

    /// Evaluates live `MediaQueryList`s for this page and fires `change` events if any flipped.
    pub fn flush_media_query_changes(self: &Rc<Self>) {
        if self.is_disposed() || self.media_queries.borrow().is_empty() {
            return;
        }
        for (target, query, matches) in self.media_query_changes() {
            self.fire_media_query_change(target, &query, matches);
        }
    }

    /// Fires a trusted `change` (MediaQueryListEvent) at a `MediaQueryList`
    /// target from `media_query_changes`. Call outside DOM/layout borrows.
    pub fn fire_media_query_change(self: &Rc<Self>, target: TargetKey, query: &str, matches: bool) {
        let event = crate::event::EventCore::trusted(
            self,
            crate::event::EventInterface::MediaQueryListEvent,
            "change",
            false,
            false,
        );
        {
            let mut fields = event.fields.borrow_mut();
            fields.media_query = query.to_owned();
            fields.media_matches = matches;
        }
        crate::target::fire(self, target, &event);
    }

    /// Evaluates live `ContainerQueryList` objects on this document and dispatches
    /// `change` events for any whose `matches` state flipped in an active document.
    pub fn process_container_queries(self: &Rc<Self>) {
        if self.is_disposed() || self.container_queries.borrow().is_empty() {
            return;
        }
        let entries: Vec<_> = {
            let list = self.container_queries.borrow();
            list.iter()
                .filter_map(|e| {
                    let now = crate::layout_api::evaluate_container_query(&e.el, &e.query)?;
                    (e.last.replace(now) != now).then_some(e.target)
                })
                .collect()
        };
        for target in entries {
            let event = crate::event::EventCore::trusted(
                self,
                crate::event::EventInterface::Event,
                "change",
                false,
                false,
            );
            crate::target::fire(self, target, &event);
        }
    }

    pub fn window_target(&self) -> Option<TargetKey> {
        let doc = self.document();
        self.window_keys.borrow().iter().find(|(d, _)| *d == doc).map(|(_, k)| *k)
    }

    /// All Window event-target keys ever bound for `doc`, including after `detach()`.
    pub(crate) fn window_keys_for(&self, doc: NodeId) -> Vec<TargetKey> {
        self.window_keys
            .borrow()
            .iter()
            .chain(self.retired_window_keys.borrow().iter())
            .filter(|(d, _)| *d == doc)
            .map(|(_, k)| *k)
            .collect()
    }

    pub(crate) fn is_window_key(&self, key: TargetKey) -> bool {
        // A node's key is never a window's. Detached active-but-not-fully-active documents keep
        // their retired window key so held `Window` references continue to resolve as targets.
        matches!(key, TargetKey::Other(_))
            && self
                .window_keys
                .borrow()
                .iter()
                .chain(self.retired_window_keys.borrow().iter())
                .any(|(_, k)| *k == key)
    }

    pub(crate) fn node_identity(&self, id: NodeId) -> IdentityKey {
        IdentityKey(self.id, (u64::from(id.generation()) << 32) | u64::from(id.index()))
    }
    pub(crate) fn other_identity(&self, key: u64) -> IdentityKey {
        IdentityKey(self.id | OTHER_NS, key)
    }
    pub(crate) fn event_identity(&self, event: u64) -> IdentityKey {
        IdentityKey(self.id | EVENT_NS, event)
    }
    /// Installs the clock `Event.timeStamp` reads: milliseconds since the
    /// document's time origin, as `performance.now()` reports them.
    pub fn set_event_clock(self: &Rc<Self>, clock: Rc<dyn Fn(std::time::Instant) -> f64>) {
        *self.event_clock.borrow_mut() = Some(clock);
        self.add_finished_fetches();
    }
    /// The document's clock now, if the embedder installed one.
    pub(crate) fn event_time(&self) -> Option<f64> {
        self.event_clock.borrow().as_ref().map(|clock| clock(std::time::Instant::now()))
    }
    pub(crate) fn clock_for_entries(&self) -> Option<Rc<dyn Fn(std::time::Instant) -> f64>> {
        self.event_clock.borrow().clone()
    }
    pub(crate) fn next_event_id(&self) -> u64 {
        let n = self.next_event.get();
        self.next_event.set(n + 1);
        n
    }

    /// Releases a wrapper's node reference (called from payload drop).
    pub(crate) fn release_node(&self, id: NodeId) {
        self.release_nodes(std::slice::from_ref(&id));
    }
    /// [`PageDom::release_node`] for each of `ids`, under one borrow.
    pub(crate) fn release_nodes(&self, ids: &[NodeId]) {
        match self.dom.try_borrow_mut() {
            Ok(mut d) => ids.iter().for_each(|&id| d.release(id)),
            Err(_) => self.pending_release.borrow_mut().extend_from_slice(ids),
        }
    }

    /// Frees the DOM nodes that wrappers released since the last safe point
    /// (deferred releases applied, then `Dom::collect_garbage`): the node
    /// part of a mid-task drain of finalized wrappers (see
    /// `mutation_observer::install`), the rest of [`PageDom::after_task`]
    /// waiting for the task's end. Skipped while the DOM is borrowed.
    pub(crate) fn sweep_released_nodes(&self) {
        let Ok(mut dom) = self.dom.try_borrow_mut() else { return };
        for id in std::mem::take(&mut *self.pending_release.borrow_mut()) {
            dom.release(id);
        }
        if dom.has_gc_candidates() {
            dom.collect_garbage();
            self.trim_node_wrappers(dom.slot_count() as usize);
        }
    }

    /// Ends the wrapper table where the DOM's slots end (`Dom::collect_garbage`
    /// gives back the free slots past the last node once a large document
    /// ended): the entries past it are of freed nodes, so empty, apart from a
    /// wrapper whose payload is not dropped yet, which stays.
    fn trim_node_wrappers(&self, slots: usize) {
        let Ok(mut table) = self.node_wrappers.try_borrow_mut() else { return };
        if table.len() <= slots {
            return;
        }
        let used = table[slots..].iter().rposition(|e| e.iter().any(|(_, raw)| *raw != 0)).map_or(0, |i| i + 1);
        table.truncate(slots + used);
        let keep = (table.len() * 2).max(1024);
        if table.capacity() > keep * 2 {
            table.shrink_to(keep);
        }
    }

    /// A scheduled resize gather or callback can still change layout.
    pub fn pending_resize_observer_work(&self) -> bool {
        self.resizes.pending_work()
    }

    /// Resize work owed now: queued callbacks or a gather owed to a changed
    /// layout, not the pacing wake of a moving animation. A press waits for
    /// it, and a settle brings it forward; a pacing wake samples at the frame
    /// interval (bringing it forward lays the whole document out again, for
    /// every action on a page whose transitions run).
    pub fn owed_resize_observer_work(&self) -> bool {
        self.resizes.owed_work()
    }

    /// Rounds of ResizeObserver callbacks delivered so far.
    pub fn resize_observer_deliveries(&self) -> u64 {
        self.resizes.deliveries()
    }

    /// Request a current gather for input actionability without bypassing
    /// the observer callback task or changing ordinary background pacing.
    pub fn request_resize_observer_update_for_input(&self) {
        crate::resize_observer::request_update(self);
    }

    /// The next rendering update still has scroll steps to run: `scroll`
    /// events queued for it, or the re-clamp of scroll offsets a DOM change
    /// owes. Their handlers can change the page (a virtualized list renders
    /// the rows scrolled to).
    pub fn pending_scroll_work(&self) -> bool {
        !self.pending_scrolls.borrow().is_empty() || self.scroll_clamp.get().1
    }

    /// Runs what the page's next rendering update owes now instead of at
    /// the frame interval: the scroll steps as a task of their own, then a
    /// ResizeObserver gather (callbacks keep their own task). For a page
    /// with nothing else left to do, which would only sleep the interval
    /// out; a busy page keeps it, so that it does not lay out after every
    /// task.
    pub fn request_rendering_update(self: &Rc<Self>) {
        if self.is_disposed() {
            return;
        }
        if !self.pending_scroll_work() {
            return crate::resize_observer::request_update(self);
        }
        let page = self.clone();
        self.post_task(Box::new(move || {
            crate::layout_api::run_scroll_steps(&page);
            crate::resize_observer::request_update(&page);
        }));
    }

    /// Failure-only input diagnostics: observers present, callback queued,
    /// paced gather queued, and time until its pacing deadline.
    pub fn resize_observer_work_state(&self) -> (bool, bool, bool, Option<std::time::Duration>) {
        self.resizes.pending_work_state()
    }

    /// Elements IntersectionObserver v2's occluder scan has read so far (diagnostics/tests): none
    /// without a `trackVisibility` observer, at most 20,000 per layout change with one.
    pub fn intersection_occluder_scanned(&self) -> u64 {
        self.intersections.occluder_scanned()
    }

    /// Wrappers of active ResizeObservers kept alive (diagnostics/tests).
    pub fn resize_observer_pins(&self) -> usize {
        self.resizes.pins.borrow().len()
    }

    /// Document clock in milliseconds since navigation start (for animated images, etc.).
    pub fn document_now_ms(&self) -> f64 {
        crate::event::page_now_ms(self)
    }

    /// Records a CSS `image-animation` state transition on `node` to freeze/resume/reset
    /// its animated image timeline accurately.
    pub(crate) fn note_image_animation(&self, node: NodeId, value: &str) {
        let now = self.document_now_ms();
        let next = if value.eq_ignore_ascii_case("running") || value.eq_ignore_ascii_case("normal") {
            0u8
        } else if value.eq_ignore_ascii_case("paused") {
            1u8
        } else if value.eq_ignore_ascii_case("stopped") {
            2u8
        } else {
            return;
        };
        let mut map = self.image_anim_state.borrow_mut();
        let entry = map.entry(node).or_insert((0.0, None, 0));
        match next {
            0 => {
                if entry.1.is_none() {
                    entry.1 = Some(now);
                }
                entry.2 = 0;
            }
            1 => {
                if let Some(start) = entry.1.take() {
                    entry.0 += (now - start).max(0.0);
                } else if entry.2 == 0 {
                    // Was `normal`/`running` on the document clock since `0.0`.
                    entry.0 = now;
                }
                entry.2 = 1;
            }
            _ => {
                entry.0 = 0.0;
                entry.1 = None;
                entry.2 = 2;
            }
        }
    }

    /// Syncs `image_anim_state` with current computed `display` and `image-animation` styles
    /// for all `<img>` / `<video>` elements and any already-tracked elements.
    pub fn sync_image_animations(&self) {
        let Ok(dom) = self.dom.try_borrow() else { return };
        let ver = dom.version();
        if ver == self.image_anim_dom_version.get() {
            return;
        }
        let mut targets: Vec<NodeId> = Vec::new();
        if let Ok(Some(root)) = dom.document_element(self.document.get()) {
            let mut stack = vec![root];
            while let Some(id) = stack.pop() {
                if let Ok(el) = dom.element(id) {
                    if el.is_html() && matches!(&*el.name.local, "img" | "video") {
                        targets.push(id);
                    }
                }
                if let Ok(children) = dom.children(id) {
                    stack.extend(children);
                }
            }
        }
        {
            let map = self.image_anim_state.borrow();
            for &id in map.keys() {
                if !targets.contains(&id) {
                    targets.push(id);
                }
            }
        }
        if targets.is_empty() {
            self.image_anim_dom_version.set(ver);
            return;
        }
        let Some(layout) = self.try_layout() else { return };
        self.image_anim_dom_version.set(ver);
        let now = self.document_now_ms();
        let style = layout.style();

        let mut map = self.image_anim_state.borrow_mut();
        for id in targets {
            let connected = dom.is_connected(id).unwrap_or(false);
            let (hidden, anim) = if connected {
                style.image_animation_state(&dom, id).unwrap_or((true, 0))
            } else {
                (true, 0)
            };
            let next_state = if hidden { 3 } else { anim };
            let entry = map.entry(id).or_insert_with(|| {
                if next_state == 0 {
                    (0.0, Some(0.0), 0)
                } else {
                    (0.0, None, next_state)
                }
            });
            if entry.2 == next_state {
                continue;
            }
            match next_state {
                0 => {
                    // Transitioned to normal/running.
                    if entry.1.is_none() {
                        entry.1 = Some(now);
                    }
                }
                1 => {
                    // Transitioned to paused.
                    if let Some(start) = entry.1.take() {
                        entry.0 += (now - start).max(0.0);
                    }
                }
                2 | 3 => {
                    // Stopped or display: none resets the animation timeline.
                    entry.0 = 0.0;
                    entry.1 = None;
                }
                _ => {}
            }
            entry.2 = next_state;
        }
    }

    /// Current elapsed animated-image time in milliseconds for each element with tracked
    /// `image-animation` transitions.
    pub fn image_anim_times(&self) -> Vec<(NodeId, f64)> {
        self.sync_image_animations();
        let now = self.document_now_ms();
        self.image_anim_state
            .borrow()
            .iter()
            .map(|(&node, &(acc, since, _))| {
                let elapsed = acc + since.map_or(0.0, |s| (now - s).max(0.0));
                (node, elapsed)
            })
            .collect()
    }

    /// The document timeline's current time: the document's clock as the running task first
    /// read it (see `timeline_time`).
    pub(crate) fn timeline_now_ms(&self) -> f64 {
        if let Some(time) = self.timeline_time.get() {
            return time;
        }
        let time = crate::event::page_now_ms(self);
        self.timeline_time.set(Some(time));
        time
    }

    /// A rendering update starts: the document timeline's time is the update's timestamp (the
    /// `requestAnimationFrame` time) for the rest of the task, whatever read the clock before
    /// (Web Animations 1, "update animations and send events": one timeline time per update).
    pub fn set_timeline_time(&self, ms: f64) {
        self.timeline_time.set(Some(ms));
    }

    /// The running task ended: the document timeline's time is read afresh by the next one.
    /// Apart from [`PageDom::after_task`], which a browser skips for a page whose DOM the
    /// task left alone: time passes for such a page too (a timer polling an animation).
    pub fn end_task_time(&self) {
        self.timeline_time.set(None);
    }

    /// Safe point (after each task): applies deferred releases, unpins
    /// listener-holding wrappers of disconnected nodes, re-pins reconnected
    /// ones, and frees unreachable DOM nodes.
    pub fn after_task(self: &Rc<Self>) {
        self.timeline_time.set(None);
        crate::cookie_store::events::after_task(self);
        // Drawing changes no DOM: offscreen frames are committed whether or
        // not the task was otherwise quiet (one empty-list check without).
        crate::canvas::commit_frames(self);
        // Scrolling changes no DOM: deferred lazy media are checked whatever the task did.
        crate::media::lazy_after_task(self);
        // pyro: so does `content-visibility: auto` relevance (one lookup without a listener).
        crate::layout_api::schedule_content_visibility_check(self);
        if self.quiet_since_last_task() {
            return;
        }
        // pyro: inline style CSP checks no read ran yet report now (before the stamp: a blocked
        // one changes the DOM's version).
        self.resolve_inline_styles();
        // pyro: and the `on*` attributes the parser made, under a policy ([`crate::handlers::drain_inline_checked`]).
        crate::handlers::drain_inline_checked(self);
        self.flush_body_background();
        if !self.media_queries.borrow().is_empty() {
            let changed = self.dom.try_borrow().is_ok_and(|dom| {
                self.layout.try_borrow().is_ok_and(|layout| layout.style().sync_page_color_scheme(&dom))
            });
            if changed {
                crate::perf::timeline::request_rendering(self);
            }
        }
        // The DOM as this checkpoint saw it (the checkpoint's idle check
        // asks first, so asking does not consume a change).
        if let Ok(dom) = self.dom.try_borrow() {
            self.after_task_stamp.set(Some((dom.version_raw(), dom.removal_count())));
        }
        self.flush_iframe_events();
        self.update_render_blocking();
        crate::custom::run_reactions(self);
        crate::custom::run_upgrades(self);
        crate::message_channel::reconcile_ports(self);
        crate::mutation_observer::after_task(self);
        crate::svg_use::after_task(self);
        // pyro: what a responsively embedded child document's content became sizes its iframe
        // before the observers gather.
        self.sync_responsive_frames();
        if self.load_complete.get() {
            self.schedule_frame_resources();
        }
        // HTML "update the rendering": the ResizeObserver step comes before the IntersectionObserver
        // one, so its notification task is queued first (WPT resize-observer `ordering`).
        crate::resize_observer::after_task(self);
        crate::animation_events::after_task(self);
        crate::smil::after_task(self);
        // HTML "update the rendering": when a `<canvas content=drawable>` has paint work,
        // IntersectionObserver observations are calculated and delivered from the rendering
        // update step so `onpaint` runs after observation calculation and before delivery.
        if crate::html_in_canvas::has_paint_work(self) {
            if crate::intersection_observer::has_observers(self) {
                if let Some(hooks) = self.hooks() {
                    hooks.request_animation_frame();
                }
            }
        } else {
            crate::intersection_observer::after_task(self);
        }
        self.frame_resize_after_task();
        self.visual_viewport_after_task();
        crate::layout_api::schedule_scroll_clamp(self);
        crate::input::update_hover_after_task(self);
        let prune_helpers = {
            let realms = self.realms.borrow();
            let realm_count = realms.len();
            realms.values().any(|r| r.upgrade().is_none_or(|r| r.is_disposed()))
                || self.url_params_helpers.borrow().len() > realm_count
                || self.header_helpers.borrow().len() > realm_count
                || self.encoding_helpers.borrow().len() > realm_count
                || self.blob_parts.borrow().len() > realm_count
        };
        if prune_helpers {
            let realms = self.realms.borrow();
            let alive = |realm: &RealmId| realms.get(realm).and_then(|r| r.upgrade()).is_some_and(|r| !r.is_disposed());
            self.url_params_helpers.borrow_mut().retain(|realm, _| alive(realm));
            self.header_helpers.borrow_mut().retain(|realm, _| alive(realm));
            self.encoding_helpers.borrow_mut().retain(|realm, _| alive(realm));
            self.blob_parts.borrow_mut().retain(|realm, _| alive(realm));
        }
        let pending = std::mem::take(&mut *self.pending_release.borrow_mut());
        let mut dom = self.dom.borrow_mut();
        for id in pending {
            dom.release(id);
        }
        crate::target::reconcile_pins(self, &mut dom);
        dom.collect_garbage();
        self.trim_node_wrappers(dom.slot_count() as usize);
        let released = dom.take_released_listeners();
        drop(dom);
        crate::custom::prune_registry_roots(self);
        crate::target::release_listener_slots(self, released);
    }

    /// True when no step of `after_task` can have work: the DOM is unchanged
    /// since the last task (version covers tree, focus and hover), nothing is
    /// queued for release, reconciliation or observation, and no layout
    /// observer is registered (those deliver initial entries without a DOM
    /// change). Runs after every CDP command, so this is the common case.
    pub fn quiet_since_last_task(&self) -> bool {
        if self.is_disposed() {
            return false;
        }
        let Ok(dom) = self.dom.try_borrow() else { return false };
        if self.after_task_stamp.get() != Some((dom.version_raw(), dom.removal_count())) {
            return false;
        }
        !dom.has_iframe_events()
            && !dom.has_changed_popovers()
            && !dom.has_removed_fullscreen()
            && !dom.has_details_toggles()
            && !dom.has_closed_dialogs()
            && !self.render_blocking_pending(&dom)
            && !dom.has_pending_mutations()
            && !dom.has_gc_candidates()
            && !dom.has_released_listeners()
            && self.mutations.pending_drops_is_empty()
            && self.pending_release.borrow().is_empty()
            && self.pending_port_reconcile.borrow().is_empty()
            && self.new_property_pins.borrow().is_empty()
            && self.intersections.is_quiet(self, &dom)
            && self.resizes.is_quiet(self, &dom)
    }

    pub fn set_hooks(&self, hooks: Option<Rc<dyn PageHooks>>) {
        let seed = self.hooks.borrow().is_none() && hooks.is_some();
        drop(self.hooks.replace(hooks));
        if seed && !self.is_disposed() {
            let mut dom = self.dom.borrow_mut();
            dom.unwatch_iframes(self.document());
            dom.watch_iframes(self.document()).expect("page document");
            self.connected_iframes.borrow_mut().clear();
        }
        if seed && !self.is_disposed() && self.context_services.borrow().service_workers.has_registrations() {
            if let Some(this) = self.this.upgrade() {
                crate::service_worker::frame_hooked(&this);
            }
        }
    }
    pub fn hooks_secure_context(&self) -> Option<bool> {
        self.hooks().and_then(|h| h.is_secure_context())
    }
    pub fn opener_page(&self) -> Option<Rc<PageDom>> {
        self.hooks().and_then(|h| h.opener_page())
    }
    /// [`PageHooks::embedder_trustworthy`].
    pub(crate) fn hooks_embedder_trustworthy(&self) -> Option<bool> {
        self.hooks().and_then(|h| h.embedder_trustworthy())
    }
    /// The document's performance timeline (`perf/timeline.rs`).
    pub fn timeline(&self) -> &crate::perf::timeline::TimelineBuffers {
        &self.timeline
    }
    pub(crate) fn hooks(&self) -> Option<Rc<dyn PageHooks>> {
        self.hooks.borrow().clone()
    }
    /// Records that this document has at least one `fetch` or `font` preload entry.
    pub fn note_claimable_preload(&self) {
        self.has_claimable_preload.set(true);
    }
    /// Whether this document may have a claimable preload entry (fast path before building a claim request).
    pub(crate) fn has_claimable_preload(&self) -> bool {
        self.has_claimable_preload.get() || !self.dom.borrow().peek_preload_events(self.document()).is_empty()
    }
    /// [`PageHooks::claim_preload_resource`].
    pub(crate) fn claim_preload_resource(
        &self,
        request: PreloadClaimRequest,
        done: Box<dyn FnOnce(Option<Result<PreloadClaimResponse, String>>)>,
    ) -> bool {
        if !self.has_claimable_preload() {
            return false;
        }
        self.hooks().is_some_and(|h| h.claim_preload_resource(request, done))
    }
    /// The page's main-world realm: the earliest live realm without a world
    /// name (isolated worlds are named).
    pub fn main_world_realm(&self) -> Option<pyro_js::Realm> {
        if let Some(realm) = self.main_world.borrow().as_ref().and_then(|w| w.upgrade()) {
            return Some(realm);
        }
        let found = {
            let realms = self.realms.borrow();
            realms
                .iter()
                .filter_map(|(id, r)| Some((id.0, r.upgrade()?)))
                .filter(|(_, r)| r.name().is_empty())
                .min_by_key(|(id, _)| *id)
                .map(|(_, r)| r)
        };
        *self.main_world.borrow_mut() = found.as_ref().map(|r| r.downgrade());
        found
    }

    /// Records `realm` as one of this page's (bindings installed, or a
    /// listener registered from it).
    pub fn register_realm(&self, realm: &pyro_js::Realm) {
        if self.realms.borrow().contains_key(&realm.id()) {
            return;
        }
        self.realms.borrow_mut().insert(realm.id(), realm.downgrade());
        if realm.name().is_empty() && !realm.is_disposed() {
            let mut main = self.main_world.borrow_mut();
            // A live main world stays unless this realm is earlier; without
            // one, `main_world_realm` looks among all of them again.
            *main = match main.as_ref().and_then(|w| w.upgrade()) {
                Some(m) if m.id().0 < realm.id().0 => Some(m.downgrade()),
                Some(_) => Some(realm.downgrade()),
                None => None,
            };
        }
    }

    /// Forgets `realm` (disposed).
    pub(crate) fn unregister_realm(&self, realm: RealmId) {
        self.realms.borrow_mut().remove(&realm);
        let mut main = self.main_world.borrow_mut();
        if main.as_ref().and_then(|w| w.upgrade()).is_none_or(|m| m.id() == realm) {
            *main = None;
        }
    }

    /// How many tasks [`Self::post_task`] queued: two reads that agree had no task queued between.
    pub(crate) fn posted_tasks(&self) -> u64 {
        self.posted_tasks.get()
    }
    pub(crate) fn post_task(&self, task: Box<dyn FnOnce()>) {
        self.posted_tasks.set(self.posted_tasks.get().wrapping_add(1));
        match self.hooks() {
            Some(h) => h.post_task(task),
            None => task(),
        }
    }
    pub(crate) fn post_delayed_task(&self, delay: std::time::Duration, task: Box<dyn FnOnce()>) {
        match self.hooks() {
            Some(h) => h.post_delayed_task(delay, task),
            None => task(),
        }
    }
    pub(crate) fn download(&self, request: DownloadRequest) {
        if let Some(h) = self.hooks() {
            h.download(request);
        }
    }
    /// The embedder started a navigation of this document's frame on the
    /// document's behalf (script `location`/`navigation.navigate`), outside
    /// [`PageDom::navigate`].
    pub fn note_navigation_request(&self) {
        self.navigation_requests.set(self.navigation_requests.get().wrapping_add(1));
        self.note_navigation_started();
    }
    pub(crate) fn navigation_requests(&self) -> u32 {
        self.navigation_requests.get()
    }
    /// Where the document is shown ([`PageHooks::container`]).
    pub(crate) fn container(&self) -> FrameContainer {
        if self.disposed.get() || self.detached.get() {
            return FrameContainer::Detached;
        }
        match self.hooks() {
            Some(h) => h.container(),
            None => FrameContainer::Detached,
        }
    }
    /// Whether `req` asks the document's own frame for another document:
    /// not a request for another frame or a new window (that navigable's
    /// business), a `javascript:` URL or a fragment navigation. Only such a
    /// request takes a [`PageDom::navigation_started`] number.
    pub fn starts_document_navigation(&self, req: &NavigationRequest) -> bool {
        if !req.target.as_deref().is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("_self")) {
            return false;
        }
        let Ok(target) = pyro_net::Url::parse(&req.url) else { return true };
        if target.scheme() == "javascript" {
            return false;
        }
        let fragment = req.method == "GET" && req.body.is_none() && target.fragment().is_some() && {
            let current = self.dom.try_borrow().ok().and_then(|dom| dom.document_url_parsed(self.document()).ok().flatten().cloned());
            current.is_some_and(|mut current| {
                let mut target = target.clone();
                current.set_fragment(None);
                target.set_fragment(None);
                current == target
            })
        };
        !fragment
    }
    pub(crate) fn navigate(&self, req: NavigationRequest) {
        // A `javascript:` URL is no navigation of the frame to another
        // document: a task runs its script. It takes no number
        // ([`PageDom::navigation_started`]), so it neither supersedes what
        // was started before it nor is superseded: several followed in one
        // task all run, as in Chrome (WPT url/javascript-urls.window.js).
        // Neither does a fragment navigation (HTML "navigate" returns to
        // "navigate to a fragment" before it sets the ongoing navigation): a
        // link to `#` whose click handler submits a form leaves the planned
        // submission alone.
        if req.target.as_deref().is_none_or(|t| t.is_empty() || t.eq_ignore_ascii_case("_self")) {
            self.navigation_requests.set(self.navigation_requests.get().wrapping_add(1));
        }
        if self.starts_document_navigation(&req) {
            self.note_navigation_started();
        }
        if self.scripting_disabled() && is_javascript_url(&req.url) {
            return;
        }
        if let Some(h) = self.hooks() {
            h.navigate(req);
        }
    }
    /// A message this document posted is still to be delivered: its `load` waits (HTML queues
    /// the `load` task after the message tasks its parsing queued; the embedder fires `load` at a
    /// checkpoint, after them only when it waits for them).
    pub fn messages_delay_load(&self) -> bool {
        self.outgoing_messages.get() > 0
    }
    /// Whether this document is a Document Picture-in-Picture window's (`popup::open_document_pip`).
    pub fn is_document_pip(&self) -> bool {
        self.document_pip.get()
    }
    /// The window's current target name (`window.name`).
    pub fn window_name(&self) -> String {
        self.window_name.borrow().clone()
    }
    /// Records the window's current target name (`window.name = ...`).
    pub fn set_window_name(&self, name: &str) {
        *self.window_name.borrow_mut() = name.to_owned();
    }
    /// The opener of this Picture-in-Picture window's document.
    pub(crate) fn document_pip_opener(&self) -> Option<Rc<PageDom>> {
        if !self.document_pip.get() {
            return None;
        }
        self.pip_peer.borrow().upgrade()
    }
    /// Makes `pip` the Document Picture-in-Picture window of `opener`: the two share user activation.
    pub(crate) fn link_document_pip(opener: &Rc<PageDom>, pip: &Rc<PageDom>) {
        pip.document_pip.set(true);
        *pip.pip_peer.borrow_mut() = Rc::downgrade(opener);
        *opener.pip_peer.borrow_mut() = Rc::downgrade(pip);
    }
    pub(crate) fn popup_command(&self, popup: Rc<crate::popup::PopupState>, command: crate::popup::PopupCommand) {
        // (A Picture-in-Picture window closes rather than navigate: `popup::document_pip_command`.)
        let command = crate::popup::document_pip_command(&popup, command);
        if let Some(h) = self.hooks() {
            h.popup_command(popup, command);
        }
    }
    /// A popup (a top-level context a script opened with window features) may be resized and moved
    /// by script; other windows ignore it (CSSOM View `resizeTo`, Chrome).
    pub(crate) fn is_script_sizable_window(&self) -> bool {
        (self.window_chrome.get().0 || self.script_sizable.get()) && !self.nested_frame.get()
    }
    pub(crate) fn resize_window(&self, width: u32, height: u32) {
        if let Some(h) = self.hooks() {
            h.resize_window(width, height);
        } else {
            let mut vp = self.device_viewport();
            vp.width = width;
            vp.height = height;
            self.set_viewport(vp);
        }
    }
    pub(crate) fn close_window(&self) {
        if let Some(h) = self.hooks() {
            h.close_window();
        }
    }
    pub(crate) fn network_delivery(&self, id: pyro_net::RequestId, frontier: pyro_net::NetworkDelivery) {
        if !self.is_disposed() {
            let hooks = self.hooks();
            if let Some(hooks) = hooks {
                hooks.network_delivery(id, frontier);
            }
        }
    }
    pub fn remote_poster(&self) -> Option<RemotePoster> {
        self.hooks().and_then(|h| h.remote_poster())
    }
    pub(crate) fn thread_poster(&self) -> Option<RemotePoster> {
        self.hooks().and_then(|h| h.thread_poster())
    }
    pub(crate) fn frame_document(&self, iframe: NodeId) -> Option<NodeId> {
        self.hooks().and_then(|h| h.frame_document(iframe))
    }
    pub(crate) fn frame_page_dom(&self, iframe: NodeId) -> Option<Rc<PageDom>> {
        self.hooks().and_then(|h| h.frame_page_dom(iframe))
    }
    pub(crate) fn sibling_realms(&self, s: &pyro_js::Scope<'_>) -> Vec<pyro_js::Realm> {
        self.hooks().map(|h| h.sibling_realms(s)).unwrap_or_default()
    }
    /// The wrapper of `id` in a sibling realm of `s`: the one alive there, or
    /// a new one when the node was created in that realm's document (a node
    /// belongs to the realm of the document it was created in, whichever
    /// realm first asks for it and whichever document it has moved to).
    pub(crate) fn sibling_wrapper<'s>(
        &self,
        s: &pyro_js::Scope<'s>,
        id: NodeId,
    ) -> pyro_js::JsResult<Option<pyro_js::Object<'s>>> {
        let siblings = self.sibling_realms(s);
        if siblings.is_empty() {
            return Ok(None);
        }
        let existing = siblings.iter().find_map(|realm| {
            let scope = realm.scope().ok()?;
            let owner = crate::target::page_of(&scope).ok()?;
            let wrapper = owner.node_wrapper(&scope, id)?;
            pyro_js::Persistent::new(&scope, wrapper.value()).get(s).as_object()
        });
        if existing.is_some() {
            return Ok(existing);
        }
        let Ok(home) = self.dom.borrow().creation_document(id) else { return Ok(None) };
        if home == self.document() {
            return Ok(None);
        }
        for realm in &siblings {
            let Ok(scope) = realm.scope() else { continue };
            let Ok(owner) = crate::target::page_of(&scope) else { continue };
            if owner.document() == home && !owner.is_disposed() && Rc::ptr_eq(&owner.dom, &self.dom) {
                let wrapper = crate::node::wrap_node(&scope, &owner, id)?;
                return Ok(pyro_js::Persistent::new(&scope, wrapper.value()).get(s).as_object());
            }
        }
        Ok(None)
    }
    /// A realm that may hold listeners of a target of this page: its own, or a
    /// sibling document's when the target's wrapper was made there.
    pub(crate) fn listener_realm(&self, id: pyro_js::RealmId) -> Option<pyro_js::Realm> {
        self.realms.borrow().get(&id).and_then(|w| w.upgrade()).or_else(|| pyro_js::Realm::by_id(id))
    }
    pub(crate) fn frame_document_value<'s>(
        &self,
        s: &pyro_js::Scope<'s>,
        iframe: NodeId,
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        match self.hooks() {
            Some(hooks) => hooks.frame_document_value(s, iframe),
            None => Ok(None),
        }
    }
    pub(crate) fn frame_window<'s>(
        &self,
        s: &pyro_js::Scope<'s>,
        iframe: NodeId,
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        Ok(self.hooks().and_then(|h| h.frame_window(s, iframe)))
    }
    pub(crate) fn named_child_window<'s>(
        &self,
        s: &pyro_js::Scope<'s>,
        name: &str,
    ) -> Option<Option<pyro_js::Value<'s>>> {
        self.hooks().and_then(|h| h.named_child_window(s, name))
    }

    /// `document.readyState` maintained by the loader ("loading",
    /// "interactive", "complete").
    pub fn set_ready_state(&self, doc: NodeId, state: &'static str) {
        if doc == self.document() {
            // A viewport `<meta>` the parser met is taken while still loading.
            self.sync_viewport_meta();
        }
        self.ready.borrow_mut().insert(doc, state);
        // Expect links only block rendering while the document is loading.
        self.render_blocking_changed();
    }
    pub fn ready_state(&self, doc: NodeId) -> &'static str {
        self.ready.borrow().get(&doc).copied().unwrap_or("complete")
    }

    /// `document.visibilityState` is "hidden" (`document.hidden`): the document was unloaded, or its window
    /// is minimized.
    pub fn is_hidden(&self) -> bool {
        self.hidden.get() || self.window_hidden.get() || self.prerendering.get()
    }
    /// `document.prerendering`: the document is being prerendered and not activated yet.
    pub fn is_prerendering(&self) -> bool {
        self.prerendering.get()
    }
    /// Marks the document as prerendering (the embedder does it as the document is made in a
    /// prerendering navigable); activation clears it ([`crate::lifecycle::activate_prerender`]).
    pub fn set_prerendering(&self, on: bool) {
        self.prerendering.set(on);
    }
    /// Records whether this document carried `Supports-Loading-Mode: prerender-cross-origin-frames`.
    pub fn set_prerender_cross_origin_frames(&self, on: bool) {
        self.prerender_cross_origin_frames.set(on);
    }
    /// Whether child cross-origin iframes may load while this document is prerendering.
    pub fn allows_prerender_cross_origin_frames(&self) -> bool {
        self.prerender_cross_origin_frames.get()
    }
    /// `PerformanceNavigationTiming.activationStart` in ms since the time origin; 0 for a document
    /// that was not prerendered.
    pub fn activation_start(&self) -> f64 {
        self.activation_start.get()
    }
    /// HTML "delay while prerendering": while the document is prerendering, queues `work` to run
    /// at activation (after `prerenderingchange`) and returns `None`; otherwise hands `work` back,
    /// and the caller does it now.
    pub fn when_activated(&self, work: Box<dyn FnOnce()>) -> Option<Box<dyn FnOnce()>> {
        if !self.prerendering.get() {
            return Some(work);
        }
        self.activation_queue.borrow_mut().push(work);
        None
    }
    /// How many calls wait for activation (a counter for tests).
    pub fn deferred_until_activation(&self) -> usize {
        self.activation_queue.borrow().len()
    }
    pub(crate) fn take_activation_queue(&self) -> Vec<Box<dyn FnOnce()>> {
        std::mem::take(&mut *self.activation_queue.borrow_mut())
    }
    pub(crate) fn finish_prerendering(&self, activation_start: f64) {
        self.prerendering.set(false);
        self.activation_start.set(activation_start);
    }
    /// The document was unloaded (`lifecycle::unload`), for good.
    pub(crate) fn is_unloaded(&self) -> bool {
        self.hidden.get()
    }
    /// Whether the window the document is in is minimized.
    pub fn window_hidden(&self) -> bool {
        self.window_hidden.get()
    }
    /// Records that the window is minimized or restored, firing nothing: for a document made in a window
    /// that is already minimized. A change in a live document goes through [`crate::lifecycle::set_window_hidden`].
    pub fn set_window_hidden_state(&self, hidden: bool) {
        self.window_hidden.set(hidden);
    }
    pub(crate) fn set_hidden(&self, hidden: bool) {
        if self.hidden.replace(hidden) != hidden {
            // Sensor readings withheld from a hidden document are delivered when it is shown again.
            crate::sensors::state_changed(self);
        }
    }
    /// HTML "unload counter" above 0: the document's `beforeunload` listeners are running, or it
    /// is being unloaded (`pagehide`, `unload`, and after). History traversals it asks for are
    /// ignored.
    pub fn in_unload(&self) -> bool {
        self.unloading.get() || self.before_unload_depth.get() > 0
    }

    /// Records that `beforeunload` fired for a navigation about to start ([`Self::take_before_unload_fired`]).
    pub fn mark_before_unload_fired(&self, fired: bool) {
        self.before_unload_fired.set(fired);
    }

    /// Whether `beforeunload` already fired for the navigation now starting; clears it.
    pub fn take_before_unload_fired(&self) -> bool {
        self.before_unload_fired.replace(false)
    }

    pub(crate) fn enter_before_unload(&self) {
        self.before_unload_depth.set(self.before_unload_depth.get() + 1);
    }

    pub(crate) fn leave_before_unload(&self) {
        self.before_unload_depth.set(self.before_unload_depth.get().saturating_sub(1));
    }

    pub fn ignore_opens_during_unload(&self) -> bool {
        self.ignore_opens_during_unload.get() > 0
    }

    pub fn enter_ignore_opens_during_unload(&self) {
        self.ignore_opens_during_unload.set(self.ignore_opens_during_unload.get() + 1);
    }

    pub fn leave_ignore_opens_during_unload(&self) {
        self.ignore_opens_during_unload.set(self.ignore_opens_during_unload.get().saturating_sub(1));
    }

    /// Marks the document as unloading; false when it already was.
    pub(crate) fn start_unloading(&self) -> bool {
        !self.unloading.replace(true)
    }

    /// The document's Navigation Timing marks so far.
    pub fn timing(&self) -> DocumentTiming {
        self.timing.get()
    }
    /// Records `mark` at the event clock's current time (once per document).
    pub(crate) fn note_timing(&self, mark: fn(&mut DocumentTiming) -> &mut Option<f64>) {
        let Some(now) = self.event_time() else { return };
        let mut timing = self.timing.get();
        let slot = mark(&mut timing);
        if slot.is_none() {
            *slot = Some(now);
            self.timing.set(timing);
        }
    }

    pub(crate) fn remember_focus_value(&self, el: NodeId) {
        let mut dom = self.dom.borrow_mut();
        dom.clear_edited_since_focus(el);
        if let Ok(v) = dom.value(el) {
            self.focus_values.borrow_mut().insert(el, v);
        }
    }
    pub(crate) fn take_focus_value(&self, el: NodeId) -> Option<String> {
        self.focus_values.borrow_mut().remove(&el)
    }
    pub(crate) fn begin_click(&self, el: NodeId) -> bool {
        let mut c = self.clicking.borrow_mut();
        if c.contains(&el) {
            return false;
        }
        c.push(el);
        true
    }
    pub(crate) fn end_click(&self, el: NodeId) {
        self.clicking.borrow_mut().retain(|&x| x != el);
    }
    pub(crate) fn begin_submit(&self, form: NodeId) -> bool {
        let mut c = self.submitting.borrow_mut();
        if c.contains(&form) {
            return false;
        }
        c.push(form);
        true
    }
    pub(crate) fn end_submit(&self, form: NodeId) {
        self.submitting.borrow_mut().retain(|&x| x != form);
    }
    /// Embedder: an `<img>` started (`pending`) or finished loading the
    /// resource for `src` (the attribute value); `None` forgets the image.
    pub fn set_image_state(&self, el: NodeId, src: Option<&str>, pending: bool) {
        match src {
            Some(src) => {
                let mut images = self.images.borrow_mut();
                // Elements collected since (`new Image()` beacons): amortized O(1).
                if images.len() >= self.images_sweep_at.get() {
                    if let Ok(dom) = self.dom.try_borrow() {
                        images.retain(|id, _| dom.is_alive(*id));
                        self.images_sweep_at.set((images.len() * 2).max(64));
                    }
                }
                images.insert(el, (src.to_owned(), pending, false));
            }
            None => {
                self.images.borrow_mut().remove(&el);
                crate::image_decode::reject_all(self, el);
            }
        }
        // A new load, or none: the old bytes are not the image's any more.
        if pending || src.is_none() {
            self.forget_image_bytes(el);
        }
    }

    /// pyro: adds what the completed request for `url` in CORS state `cors` gave to the list of
    /// available images (HTML "update the image data": a successful load), replacing an older
    /// entry for it. The bytes are kept within a budget of their own.
    pub fn record_css_image_dimensions(&self, url: &str, dims: (f64, f64)) {
        let mut map = self.css_image_dims.borrow_mut();
        if map.len() < 512 || map.contains_key(url) {
            map.insert(url.to_owned(), dims);
        }
        drop(map);
        self.css_image_gen.set(self.css_image_gen.get().wrapping_add(1));
        if self.timeline().soft_armed() {
            crate::perf::timeline::request_rendering(self);
        }
    }

    pub fn css_image_gen(&self) -> u64 {
        self.css_image_gen.get()
    }

    pub fn set_node_ambient(&self, node: NodeId, id: u64) {
        if id != 0 {
            let mut map = self.node_ambient.borrow_mut();
            if map.len() < 256 || map.contains_key(&node) {
                map.insert(node, id);
            }
        }
    }

    pub fn node_ambient(&self, node: NodeId) -> u64 {
        self.node_ambient.borrow().get(&node).copied().unwrap_or(0)
    }

    pub fn bfcache_gate(&self) -> &Arc<BfCacheGate> {
        &self.bfcache_gate
    }

    pub fn bfcache_owner(&self) -> BfCacheOwner {
        match &*self.bfcache_owner.borrow() {
            BfCacheOwner::None => BfCacheOwner::Single(self.bfcache_gate.clone()),
            other => other.clone(),
        }
    }

    pub fn set_bfcache_owner(&self, owner: BfCacheOwner) {
        *self.bfcache_owner.borrow_mut() = owner;
    }

    pub fn defer_bfcache_task(&self, f: Box<dyn FnOnce()>) {
        self.bfcache_deferred.borrow_mut().push(f);
    }

    pub fn take_bfcache_deferred(&self) -> Vec<Box<dyn FnOnce()>> {
        std::mem::take(&mut *self.bfcache_deferred.borrow_mut())
    }

    pub fn note_websocket_open(&self, delta: isize) {
        let cur = self.open_websockets.get() as isize;
        self.open_websockets.set((cur + delta).max(0) as usize);
    }

    pub fn note_rtc_open(&self, delta: isize) {
        let cur = self.open_rtc.get() as isize;
        self.open_rtc.set((cur + delta).max(0) as usize);
    }

    pub fn note_media_track(&self, delta: isize) {
        let cur = self.live_media_tracks.get() as isize;
        self.live_media_tracks.set((cur + delta).max(0) as usize);
    }

    pub fn set_keyboard_locked(&self, locked: bool) {
        self.keyboard_locked.set(locked);
    }

    pub fn add_bfcache_blocking_reason(&self, reason: &str) {
        let mut reasons = self.bfcache_reasons.borrow_mut();
        if !reasons.iter().any(|r| r == reason) {
            reasons.push(reason.to_owned());
        }
    }

    pub fn bfcache_blocking_reasons(&self) -> Vec<String> {
        let mut reasons = self.bfcache_reasons.borrow().clone();
        let mut push = |r: &str| {
            if !reasons.iter().any(|existing| existing == r) {
                reasons.push(r.to_owned());
            }
        };
        if self.open_websockets.get() > 0 {
            push("websocket");
        }
        if self.open_rtc.get() > 0 {
            push("rtc");
        }
        if self.live_media_tracks.get() > 0 {
            push("mediastream");
        }
        if self.keyboard_locked.get() {
            push("keyboard-lock");
        }
        if self.has_inflight_keepalive_fetch() {
            push("fetch");
        }
        if self.window_target().is_some_and(|w| self.dom.borrow().listener_count_for(w, "unload") > 0) {
            push("unload-listener");
        }
        reasons
    }

    pub fn set_not_restored_reasons(&self, nrr: Option<crate::performance::NotRestoredReasons>) {
        *self.not_restored_reasons.borrow_mut() = nrr;
    }

    pub fn not_restored_reasons(&self) -> Option<crate::performance::NotRestoredReasons> {
        self.not_restored_reasons.borrow().clone()
    }

    pub fn css_image_dimensions(&self, url: &str) -> Option<(f64, f64)> {
        self.css_image_dims.borrow().get(url).copied()
    }

    pub fn note_web_font_loaded(self: &Rc<Self>) {
        crate::perf::lcp::note_web_font_loaded(self);
    }

    pub fn remember_available_image(&self, url: &str, cors: u8, image: AvailableImage) {
        let mut list = self.available_images.borrow_mut();
        list.retain(|(key, existing)| {
            key.0 != url || key.1 != cors || existing.request_referrer.is_some() != image.request_referrer.is_some()
        });
        list.push(((url.to_owned(), cors), image));
        if list.len() > MAX_AVAILABLE_IMAGES {
            list.remove(0);
        }
        // Over the byte budget: the oldest entries keep their sizes, not their bytes.
        let mut total = 0;
        for (_, entry) in list.iter_mut().rev() {
            if let Some((bytes, _)) = &entry.bytes {
                total += bytes.bytes().len();
                if total > MAX_AVAILABLE_IMAGE_BYTES {
                    entry.bytes = None;
                }
            }
        }
    }

    /// Embedder: SVG `<image>` `el`'s request for `url` gave no image (`Some(url)`: a network
    /// error, a status outside 2xx or bytes that are no image), or it did (`None`). A canvas
    /// treats such an element as broken (`HTML` "check the usability of the image argument").
    pub fn set_svg_image_broken(&self, el: NodeId, url: Option<&str>) {
        let mut broken = self.svg_images_broken.borrow_mut();
        match url {
            Some(url) => {
                broken.insert(el, url.to_owned());
            }
            None => {
                broken.remove(&el);
            }
        }
    }

    /// pyro: whether SVG `<image>` `el`'s request for `url` gave no image.
    pub(crate) fn svg_image_broken(&self, el: NodeId, url: &str) -> bool {
        self.svg_images_broken.borrow().get(&el).is_some_and(|u| u == url)
    }

    /// pyro: the URLs in the list of available images (any CORS state).
    pub fn available_image_urls(&self) -> Vec<String> {
        self.available_images.borrow().iter().map(|((url, _), _)| url.clone()).collect()
    }

    /// pyro: the list of available images' entry for `url` in CORS state `cors`.
    pub fn available_image(&self, url: &str, cors: u8) -> Option<AvailableImage> {
        let list = self.available_images.borrow();
        list.iter().rev().find(|(key, _)| key.0 == url && key.1 == cors).map(|(_, image)| image.clone())
    }

    pub fn available_html_image(&self, url: &str, cors: u8, policy: pyro_net::ReferrerPolicy, source: Option<pyro_net::Url>) -> Option<AvailableImage> {
        let chain = pyro_net::referrer::ReferrerChain::new(source, policy);
        let referer = chain.header(&pyro_net::Url::parse(url).ok()?);
        let identity = (policy, chain.referrer, referer);
        self.available_images.borrow().iter().rev()
            .find(|(key, image)| key.0 == url && key.1 == cors && image.request_referrer.as_ref() == Some(&identity))
            .map(|(_, image)| image.clone())
    }

    /// pyro: HTML "update the image data" step 7, done when the image's state is asked for before
    /// the embedder saw its new source: an `<img>` whose `src` (no `srcset`, not in a `<picture>`)
    /// is in the list of available images is completely available at once, with its natural
    /// size and (for a canvas) its bytes. Whether it was.
    pub(crate) fn adopt_available_image(&self, el: NodeId) -> bool {
        let (src, url, cors) = {
            let dom = self.dom.borrow();
            let Ok(Some(src)) = dom.get_attribute(el, "src") else { return false };
            if src.trim().is_empty() || dom.get_attribute(el, "srcset").ok().flatten().is_some() {
                return false;
            }
            let in_picture = dom
                .parent(el)
                .ok()
                .flatten()
                .and_then(|p| dom.element(p).ok().map(|e| e.is_html() && &*e.name.local == "picture"))
                .unwrap_or(false);
            if in_picture {
                return false;
            }
            let cors = match dom.get_attribute(el, "crossorigin").ok().flatten() {
                None => 0,
                Some(v) if v.eq_ignore_ascii_case("use-credentials") => 2,
                Some(_) => 1,
            };
            (src.to_owned(), crate::html::resolve_url(&dom, el, src.trim()), cors)
        };
        if self.images.borrow().get(&el).is_some_and(|(loading, _, _)| *loading == src) {
            return false;
        }
        let policy = pyro_net::ReferrerPolicy::from_attribute(self.dom.borrow().get_attribute(el, "referrerpolicy").ok().flatten())
            .unwrap_or_else(|| self.referrer_policy());
        let Some(image) = self.available_html_image(&url, cors, policy, self.document_url_parsed()) else { return false };
        self.set_image_state(el, Some(&src), false);
        {
            let mut dom = self.dom.borrow_mut();
            dom.set_natural_size(el, image.natural);
            dom.set_reported_natural_size(el, image.reported);
            dom.set_animated_image(el, image.animated);
        }
        if let Some((bytes, clean)) = image.bytes {
            self.set_image_bytes(el, bytes.bytes().clone(), clean);
            self.set_image_fragment(el, image.fragment.clone());
        }
        true
    }

    /// pyro: `el`'s bytes taken from the list of available images when it kept none of its own:
    /// an image that loaded before the document first used a canvas API kept none
    /// ([`PageDom::wants_image_bytes`]: `createImageBitmap(img)` in the `load` handler of a
    /// `new Image()`, WPT html/canvas/element/manual/imagebitmap), while the list keeps the
    /// request's bytes whatever the document draws. Only for an `src` (no `srcset`, not in a
    /// `<picture>`), whose request the list is keyed by. Whether `el` has bytes now.
    pub(crate) fn adopt_available_image_bytes(&self, el: NodeId) -> bool {
        if self.image_bytes.borrow().contains_key(&el) {
            return true;
        }
        let (url, cors, policy) = {
            let dom = self.dom.borrow();
            let Ok(Some(src)) = dom.get_attribute(el, "src") else { return false };
            if src.trim().is_empty() || dom.get_attribute(el, "srcset").ok().flatten().is_some() {
                return false;
            }
            let in_picture = dom
                .parent(el)
                .ok()
                .flatten()
                .and_then(|p| dom.element(p).ok().map(|e| e.is_html() && &*e.name.local == "picture"))
                .unwrap_or(false);
            if in_picture {
                return false;
            }
            let cors = match dom.get_attribute(el, "crossorigin").ok().flatten() {
                None => 0,
                Some(v) if v.eq_ignore_ascii_case("use-credentials") => 2,
                Some(_) => 1,
            };
            let policy =
                pyro_net::ReferrerPolicy::from_attribute(dom.get_attribute(el, "referrerpolicy").ok().flatten());
            (crate::html::resolve_url(&dom, el, src.trim()), cors, policy)
        };
        let policy = policy.unwrap_or_else(|| self.referrer_policy());
        let Some(image) = self.available_html_image(&url, cors, policy, self.document_url_parsed()) else {
            return false;
        };
        let Some((bytes, clean)) = image.bytes else { return false };
        self.set_image_bytes(el, bytes.bytes().clone(), clean);
        self.set_image_fragment(el, image.fragment.clone());
        self.image_bytes.borrow().contains_key(&el)
    }

    /// Whether loaded images' bytes should be kept for canvas use
    /// ([`PageDom::set_image_bytes`]): the document has a `<canvas>`, or a
    /// canvas API was used. A flag test for pages without canvases.
    pub fn wants_image_bytes(&self) -> bool {
        self.canvas_used.get() || self.dom.borrow().canvas_seen()
    }

    /// Embedder: the encoded bytes of `el`'s loaded image, kept so canvas
    /// `drawImage`/`createPattern`/`createImageBitmap` can decode it (on
    /// first use). `clean`: the response was same-origin (or CORS), so its
    /// pixels may be read back. At most [`MAX_IMAGE_BYTES_KEPT`] are kept
    /// per document; images past that draw nothing.
    pub fn set_image_bytes(&self, el: NodeId, bytes: impl Into<std::sync::Arc<Vec<u8>>>, clean: bool) {
        let bytes = bytes.into();
        self.forget_image_bytes(el);
        let mut map = self.image_bytes.borrow_mut();
        if self.image_bytes_kept.get().0 + bytes.len() > MAX_IMAGE_BYTES_KEPT {
            // Room held by collected elements: swept once per so many
            // refusals, so a document at its budget does not pay O(n) per
            // load.
            let refused = self.image_bytes_refused.get() + 1;
            self.image_bytes_refused.set(refused);
            if refused > map.len() / 8 {
                if let Ok(dom) = self.dom.try_borrow() {
                    self.image_bytes_refused.set(0);
                    map.retain(|id, entry| {
                        let alive = dom.is_alive(*id);
                        if !alive {
                            self.uncount_image_bytes(entry);
                        }
                        alive
                    });
                }
            }
            if self.image_bytes_kept.get().0 + bytes.len() > MAX_IMAGE_BYTES_KEPT {
                return;
            }
        }
        let Some(bytes) = self.retain_image_source(bytes) else { return };
        let (encoded, decoded) = self.image_bytes_kept.get();
        self.image_bytes_kept.set((encoded + bytes.bytes().len(), decoded));
        if let Some(old) = map.insert(el, ImageBytes { bytes, clean, fragment: None, decoded: None, decoded_oriented: false }) {
            self.uncount_image_bytes(&old);
        }
    }

    /// Records the final `#fragment` target id on an already-stored image entry for `el`.
    pub fn set_image_fragment(&self, el: NodeId, fragment: Option<String>) {
        if let Ok(mut map) = self.image_bytes.try_borrow_mut() {
            if let Some(entry) = map.get_mut(&el) {
                if entry.fragment != fragment {
                    if let Some(decoded) = entry.decoded.take() {
                        let (encoded, kept) = self.image_bytes_kept.get();
                        let old = decoded.as_ref().map_or(0, |b| b.byte_len());
                        self.image_bytes_kept.set((encoded, kept.saturating_sub(old)));
                    }
                    entry.fragment = fragment;
                }
            }
        }
    }

    fn forget_image_bytes(&self, el: NodeId) {
        if let Ok(mut map) = self.image_bytes.try_borrow_mut() {
            if !map.is_empty() {
                if let Some(old) = map.remove(&el) {
                    self.uncount_image_bytes(&old);
                }
            }
        }
    }

    pub fn retain_image_source(&self, bytes: std::sync::Arc<Vec<u8>>) -> Option<std::sync::Arc<pyro_raster::SourceLease>> {
        self.raster_budget()?.retain_source(bytes).ok()
    }

    pub(crate) fn raster_budget(&self) -> Option<pyro_raster::PageRasters> {
        Some(self.dom.try_borrow().ok()?.document_data(self.document()).ok()?.raster_budget.clone())
    }

    fn uncount_image_bytes(&self, entry: &ImageBytes) {
        let (encoded, decoded) = self.image_bytes_kept.get();
        let (e, d) = entry.counted();
        self.image_bytes_kept.set((encoded - e, decoded - d));
    }

    /// Bytes kept for canvas use: (encoded, decoded and cached).
    #[doc(hidden)]
    pub fn image_bytes_kept(&self) -> (usize, usize) {
        self.image_bytes_kept.get()
    }

    /// `el`'s image pixels (premultiplied) and whether they are
    /// origin-clean; decoded on first use, and cached while the document's
    /// decoded images fit [`MAX_IMAGE_DECODED_KEPT`]. `None`: no bytes were
    /// kept, they do not decode (SVG included), or the process has no room
    /// for the pixels.
    /// pyro: with `from_image`, or for an opaque (not clean) image, the pixels turned as its EXIF
    /// orientation says (CSS Images 3 § 5.1: `image-orientation: none` is ignored for an opaque
    /// image).
    /// pyro: whether the loaded `<img>` `el` shows an SVG image (its canvas bitmap may be smaller
    /// than its natural size: `pyro_canvas::codec::is_svg`).
    pub(crate) fn image_is_svg(&self, el: NodeId) -> bool {
        self.image_bytes.borrow().get(&el).is_some_and(|entry| pyro_canvas::codec::is_svg(entry.bytes.bytes()))
    }

    pub(crate) fn image_svg_lease(&self, el: NodeId) -> Option<std::sync::Arc<pyro_raster::SourceLease>> {
        let map = self.image_bytes.borrow();
        let entry = map.get(&el)?;
        pyro_canvas::codec::is_svg(entry.bytes.bytes()).then(|| entry.bytes.clone())
    }

    pub(crate) fn image_pixmap(&self, el: NodeId, from_image: bool) -> Option<(pyro_canvas::Bitmap, bool)> {
        let mut map = self.image_bytes.borrow_mut();
        let entry = map.get_mut(&el)?;
        let oriented = from_image || !entry.clean;
        if let Some(decoded) = &entry.decoded {
            if entry.decoded_oriented == oriented {
                return decoded.clone().map(|b| (b, entry.clean));
            }
            // The other orientation: decoded again in place of it.
            let (encoded, kept) = self.image_bytes_kept.get();
            let old = decoded.as_ref().map_or(0, |b| b.byte_len());
            self.image_bytes_kept.set((encoded, kept.saturating_sub(old)));
            entry.decoded = None;
        }
        entry.decoded_oriented = oriented;
        let budget = self.raster_budget()?;
        let bitmap = pyro_canvas::codec::decode_bitmap_with_fragment(
            entry.bytes.bytes(),
            oriented,
            entry.fragment.as_deref(),
            &budget,
        )?;
        let (encoded, decoded) = self.image_bytes_kept.get();
        if decoded + bitmap.byte_len() <= MAX_IMAGE_DECODED_KEPT {
            self.image_bytes_kept.set((encoded, decoded + bitmap.byte_len()));
            entry.decoded = Some(Some(bitmap.clone()));
        }
        Some((bitmap, entry.clean))
    }

    /// Like [`PageDom::image_pixmap`], but preserves wide-gamut or linear-light colour spaces
    /// (from PNG `cICP` or a non-sRGB RGB `iCCP` ICC profile) without clamping channels to sRGB.
    /// Returns `(pixmap, clean, decoded_space, optional_display_p3_pixmap)`.
    pub(crate) fn image_pixmap_with_space(
        &self,
        node: NodeId,
        oriented: bool,
    ) -> Option<(pyro_canvas::Bitmap, bool, pyro_canvas::codec::DecodedColorSpace, Option<pyro_canvas::Bitmap>, Option<std::sync::Arc<Vec<f32>>>)> {
        let wide = {
            let images = self.image_bytes.borrow();
            let entry = images.get(&node)?;
            let budget = self.raster_budget()?;
            pyro_canvas::codec::decode_wide_gamut_bitmap(entry.bytes.bytes(), oriented, &budget)
                .map(|w| (w.pixmap, entry.clean, w.space, w.display_p3, w.float_pixels.map(std::sync::Arc::new)))
        };
        if wide.is_some() {
            return wide;
        }
        self.image_pixmap(node, oriented)
            .map(|(b, clean)| (b, clean, pyro_canvas::codec::DecodedColorSpace::Srgb, None, None))
    }
    /// Decodes `node`'s image bytes without applying ICC/cICP color-space conversion
    /// (`createImageBitmap` with `colorSpaceConversion: "none"`).
    pub(crate) fn image_pixmap_raw(
        &self,
        node: NodeId,
        oriented: bool,
    ) -> Option<(pyro_canvas::Bitmap, bool)> {
        let raw = {
            let images = self.image_bytes.borrow();
            let entry = images.get(&node)?;
            let budget = self.raster_budget()?;
            pyro_canvas::codec::decode_raw_png_bitmap(entry.bytes.bytes(), &budget)
                .map(|bitmap| (bitmap, entry.clean))
        };
        raw.or_else(|| self.image_pixmap(node, oriented))
    }
    /// Records the committed document response's `Last-Modified` time (Unix milliseconds;
    /// `None`: no valid header).
    pub fn set_last_modified(&self, ms: Option<f64>) {
        self.last_modified.set(ms.filter(|ms| ms.is_finite()));
    }
    /// [`PageDom::set_last_modified`]'s time.
    pub(crate) fn last_modified(&self) -> Option<f64> {
        self.last_modified.get()
    }

    pub(crate) fn set_doc_last_modified(&self, doc: NodeId, ms: f64) {
        if ms.is_finite() {
            self.doc_last_modified.borrow_mut().insert(doc, ms);
        }
    }

    pub(crate) fn doc_last_modified(&self, doc: NodeId) -> Option<f64> {
        self.doc_last_modified.borrow().get(&doc).copied()
    }
    /// Records the committed document response's HTTP status code (`0` for non-HTTP responses).
    pub fn set_document_status(&self, status: u16) {
        self.document_status.set(status);
    }
    /// [`PageDom::set_document_status`]'s status code.
    pub(crate) fn document_status(&self) -> u16 {
        self.document_status.get()
    }
    /// HTMLImageElement.complete: no `src`, or the current `src` has
    /// finished loading (successfully or not). A `src` set since the last
    /// load started is not complete yet, as in Chromium.
    pub(crate) fn image_complete(&self, el: NodeId) -> bool {
        let (src, srcset, deferred) = {
            let dom = self.dom.borrow();
            let srcset = dom.get_attribute(el, "srcset").ok().flatten().is_some_and(|v| !v.trim().is_empty());
            (dom.get_attribute(el, "src").ok().flatten().map(str::to_owned), srcset, dom.image_deferred(el))
        };
        if deferred {
            return false;
        }
        // HTML: complete without `src` and `srcset`; a `srcset` alone is a request (the loader
        // keys it by the empty `src`).
        let Some(src) = src.or_else(|| srcset.then(String::new)) else { return true };
        let entry = self.images.borrow().get(&el).map(|(loading, pending, _)| (*loading == src, *pending));
        let complete = match entry {
            Some((true, pending)) => Some(!pending),
            // Empty or unresolvable sources are complete (broken).
            _ if src.trim().is_empty() && !srcset => {
                self.images.borrow_mut().remove(&el);
                Some(true)
            }
            // A `srcset` whose request the loader has not started yet.
            _ if srcset => Some(false),
            _ => None,
        };
        // pyro: a source the embedder has not seen yet: complete when it is an available image.
        complete.unwrap_or_else(|| self.adopt_available_image(el))
    }
    pub(crate) fn hovered(&self) -> Option<NodeId> {
        self.hovered.get().filter(|&h| self.dom.borrow().is_alive(h))
    }
    /// The hovered element even when it is no longer connected.
    pub(crate) fn hovered_raw(&self) -> Option<NodeId> {
        self.hovered.get()
    }
    pub(crate) fn set_hovered(&self, el: Option<NodeId>) {
        self.hovered.set(el);
    }
    pub(crate) fn set_press_target(&self, el: Option<NodeId>) {
        self.set_button_press_target(crate::input::MouseButton::Left, el);
    }
    pub(crate) fn set_button_press_target(&self, button: crate::input::MouseButton, el: Option<NodeId>) {
        let mut slots = self.press_targets.get();
        slots[Self::button_slot(button)] = el;
        self.press_targets.set(slots);
        if matches!(button, crate::input::MouseButton::Left | crate::input::MouseButton::None) {
            self.pressed_pseudo.set(None);
            self.opened_select_on_down.set(None);
        }
    }
    pub(crate) fn button_press_target(&self, button: crate::input::MouseButton) -> Option<NodeId> {
        self.press_targets.get()[Self::button_slot(button)].filter(|&p| self.dom.borrow().is_alive(p))
    }
    pub(crate) fn take_button_press_target(&self, button: crate::input::MouseButton) -> Option<NodeId> {
        let mut slots = self.press_targets.get();
        let taken = slots[Self::button_slot(button)].take();
        self.press_targets.set(slots);
        taken.filter(|&p| self.dom.borrow().is_alive(p))
    }
    fn button_slot(button: crate::input::MouseButton) -> usize {
        match button {
            crate::input::MouseButton::Left | crate::input::MouseButton::None => 0,
            crate::input::MouseButton::Middle => 1,
            crate::input::MouseButton::Right => 2,
            crate::input::MouseButton::Back => 3,
            crate::input::MouseButton::Forward => 4,
        }
    }
    pub(crate) fn clear_press_targets(&self) {
        self.press_targets.set([None; 5]);
    }
    pub(crate) fn dialog_return(&self, el: NodeId) -> String {
        self.dialog_returns.borrow().get(&el).cloned().unwrap_or_default()
    }
    pub(crate) fn set_dialog_return(&self, el: NodeId, v: String) {
        self.dialog_returns.borrow_mut().insert(el, v);
    }

    pub(crate) fn nonce(&self, el: NodeId, attr: Option<&str>) -> Option<String> {
        let nonces = self.nonces.borrow();
        nonces.get(&el).filter(|(over, _)| over.as_deref() == attr).map(|(_, value)| value.clone())
    }
    pub(crate) fn set_nonce(&self, el: NodeId, attr: Option<&str>, value: String) {
        self.nonces.borrow_mut().insert(el, (attr.map(str::to_owned), value));
    }
    /// `el`'s \[\[CryptographicNonce\]\] slot, as the `nonce` IDL attribute reads it: what the IDL
    /// attribute set (while the content attribute is what it was then), else the nonce that
    /// nonce hiding kept when it emptied the attribute, else the attribute (empty: none).
    pub(crate) fn cryptographic_nonce(&self, el: NodeId) -> String {
        let dom = self.dom.borrow();
        let attr = dom.get_attribute(el, "nonce").ok().flatten();
        if let Some(nonce) = self.nonce(el, attr) {
            return nonce;
        }
        if attr == Some("") {
            if let Some(hidden) = dom.hidden_nonce(el) {
                return self.nonce(el, Some(hidden)).unwrap_or_else(|| hidden.to_owned());
            }
        }
        attr.unwrap_or("").to_owned()
    }

    /// The style engine applies `sheets` (constructed sheets' ids and
    /// texts) where `scope` adopts them.
    pub(crate) fn set_adopted_sheets(&self, scope: NodeId, sheets: Vec<(u64, Rc<str>)>) {
        self.layout.borrow_mut().style_mut().set_adopted(scope, sheets);
    }

    /// A constructed sheet's applied text changed.
    pub(crate) fn set_constructed_sheet_text(&self, id: u64, text: &str) {
        self.layout.borrow_mut().style_mut().set_constructed_text(id, text);
    }

    /// A `<style>` element's sheet is read from the DOM again, after CSSOM edits.
    pub(crate) fn set_style_element_sheet(&self, owner: NodeId) {
        self.layout.borrow_mut().style_mut().add_sheet(owner, pyro_dom::style::SheetSource::StyleElement);
    }

    /// `document.title`: the first `<title>`'s text, whitespace collapsed.
    pub fn document_title(&self) -> String {
        let dom = self.dom.borrow();
        let Ok(sel) = pyro_dom::select::parse_selectors("title") else { return String::new() };
        let title = dom.query_selector(self.document(), &sel).ok().flatten();
        let text = title.and_then(|t| dom.text_content(t).ok().flatten()).unwrap_or_default();
        text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Sets the files of an `<input type=file>` (CDP DOM.setFileInputFiles).
    pub fn set_input_files(&self, input: NodeId, files: Vec<crate::file::FileEntry>) -> Result<(), pyro_dom::DomError> {
        let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
        self.dom.borrow_mut().set_file_names(input, &names)?;
        self.files.borrow_mut().insert(input, files);
        self.files_changed(input);
        Ok(())
    }

    /// Empties a file input's selection.
    pub(crate) fn clear_input_files(&self, input: NodeId) {
        if self.files.borrow_mut().remove(&input).is_some() {
            self.files_changed(input);
        }
    }

    fn files_changed(&self, input: NodeId) {
        let g = self.file_generation.get() + 1;
        self.file_generation.set(g);
        self.file_generations.borrow_mut().insert(input, g);
    }

    /// Number of wrappers pinned for listeners (diagnostics/tests).
    pub fn pinned_count(&self) -> usize {
        // SAFETY: table entries are live wrapper references (see `node_wrappers`).
        let kept = self
            .node_wrappers
            .borrow()
            .iter()
            .flatten()
            .filter(|(_, raw)| unsafe { pyro_js::WrapperRef::from_raw(*raw).is_some_and(|r| r.is_kept()) })
            .count();
        self.pinned.borrow().len() + kept
    }

    /// The reference this page holds for node `idx`'s wrapper in `realm`.
    pub(crate) fn owned_ref(&self, realm: RealmId, idx: u32) -> Option<pyro_js::WrapperRef> {
        let table = self.node_wrappers.borrow();
        let entry = table.get(idx as usize)?;
        let raw = entry.iter().find(|(r, raw)| *r == realm.0 && *raw != 0)?.1;
        // SAFETY: stored from `WrapperRef::to_raw`.
        unsafe { pyro_js::WrapperRef::from_raw(raw) }
    }

    /// The wrapper of `id` in `s`'s realm, if one is alive: from the node's
    /// slot, or (a third world, the system JavaScriptCore) the identity map.
    pub(crate) fn node_wrapper<'s>(&self, s: &pyro_js::Scope<'s>, id: NodeId) -> Option<pyro_js::Object<'s>> {
        if let Some(r) = self.owned_ref(s.realm_id(), id.index()) {
            // SAFETY: the entry is removed before the payload is freed.
            return unsafe { s.wrapper(r) };
        }
        s.lookup_identity(self.node_identity(id))
    }

    /// Whether node `idx` can keep a wrapper of `realm` in its slot.
    pub(crate) fn wrapper_slot_free(&self, realm: RealmId, idx: u32) -> bool {
        match self.node_wrappers.borrow().get(idx as usize) {
            Some(entry) => entry.iter().any(|(r, raw)| *raw == 0 || *r == realm.0),
            None => true,
        }
    }

    /// Stores `r` as node `idx`'s wrapper in `realm` (see `wrapper_slot_free`).
    pub(crate) fn remember_wrapper(&self, realm: RealmId, idx: u32, r: pyro_js::WrapperRef) {
        let mut table = self.node_wrappers.borrow_mut();
        if table.len() <= idx as usize {
            table.resize(idx as usize + 1, [(0, 0); 2]);
        }
        let entry = &mut table[idx as usize];
        let way = entry
            .iter()
            .position(|(e, raw)| *raw != 0 && *e == realm.0)
            .or_else(|| entry.iter().position(|(_, raw)| *raw == 0));
        if let Some(way) = way {
            entry[way] = (realm.0, r.to_raw());
        }
    }

    /// Removes the reference `raw` from node `idx`'s slot (its payload is
    /// being dropped).
    pub(crate) fn forget_wrapper(&self, idx: u32, raw: usize) {
        if let Some(entry) = self.node_wrappers.borrow_mut().get_mut(idx as usize) {
            for way in entry.iter_mut() {
                if way.1 == raw {
                    *way = (0, 0);
                }
            }
        }
    }

    /// Empties the node slots of a disposed world, so the next world can use
    /// them (its wrappers stop being kept by `pyro-js` when the realm is
    /// disposed; their payloads forget nothing here when they are dropped).
    pub(crate) fn forget_realm_wrappers(&self, realm: RealmId) {
        for entry in self.node_wrappers.borrow_mut().iter_mut() {
            for way in entry.iter_mut() {
                if way.0 == realm.0 && way.1 != 0 {
                    // SAFETY: a live table entry.
                    if let Some(r) = unsafe { pyro_js::WrapperRef::from_raw(way.1) } {
                        unsafe { r.set_kept(false) };
                    }
                    *way = (0, 0);
                }
            }
        }
    }

    /// Keeps node `idx`'s wrapper in `s`'s realm alive while the node is
    /// connected: its keep flag, or (no slot) a pin of `object`.
    pub(crate) fn pin_node_wrapper(&self, s: &pyro_js::Scope<'_>, idx: u32, object: pyro_js::Object<'_>) {
        match self.owned_ref(s.realm_id(), idx) {
            // SAFETY: a live table entry.
            Some(r) => unsafe { r.set_kept(true) },
            None => {
                self.pinned
                    .borrow_mut()
                    .entry((s.realm_id(), TargetKey::Node(idx)))
                    .or_insert_with(|| Persistent::new(s, object.value()));
            }
        }
    }

    /// Whether this page has any owned tracked node wrappers (`node_wrappers`).
    #[inline]
    pub(crate) fn has_owned_wrappers(&self) -> bool {
        !self.node_wrappers.borrow().is_empty()
    }

    /// Whether some wrapper in node `idx`'s slot is kept.
    pub(crate) fn node_kept(&self, idx: u32) -> bool {
        // SAFETY: live table entries.
        self.node_wrappers.borrow().get(idx as usize).is_some_and(|entry| {
            entry.iter().any(|(_, raw)| unsafe { pyro_js::WrapperRef::from_raw(*raw).is_some_and(|r| r.is_kept()) })
        })
    }

    /// Keeps node `idx`'s live wrappers (of every world) from collection.
    pub(crate) fn keep_node(&self, idx: u32) {
        if let Some(entry) = self.node_wrappers.borrow().get(idx as usize) {
            for (_, raw) in entry {
                // SAFETY: a live table entry.
                if let Some(w) = unsafe { pyro_js::WrapperRef::from_raw(*raw) } {
                    unsafe { w.set_kept(true) };
                }
            }
        }
    }

    /// Keeps the wrappers of node `id` that hold its listeners (the worlds
    /// of `callbacks`, which `target::handle_for` gave their realm), or all
    /// of them when `all` (script added properties to it): the node was
    /// just connected (`Dom::set_listener_connected_hook`). The next safe
    /// point checks the same again (`target::reconcile_pins`).
    pub(crate) fn keep_connected_listener_node(&self, id: NodeId, all: bool, callbacks: &[ListenerHandle]) {
        let idx = id.index();
        let wanted = |realm: u32| all || callbacks.iter().any(|c| (c.0 >> 32) as u32 == realm);
        if let Ok(table) = self.node_wrappers.try_borrow() {
            if let Some(entry) = table.get(idx as usize) {
                for &(realm, raw) in entry {
                    if wanted(realm) {
                        // SAFETY: a live table entry.
                        if let Some(w) = unsafe { pyro_js::WrapperRef::from_raw(raw) } {
                            unsafe { w.set_kept(true) };
                        }
                    }
                }
            }
        }
        // A world without a wrapper in the node's slot (every world on the system JavaScriptCore,
        // a third world on the patched one) finds it in its identity map, which holds it weakly:
        // it is pinned now too, else a collection later in the same task (a script that adds a
        // `load` listener to an iframe before inserting it, then makes more frames) takes the
        // wrapper and the listeners it holds before the safe point would pin it.
        let realms: Vec<pyro_js::Realm> = match self.realms.try_borrow() {
            Ok(realms) => realms.iter().filter(|(r, _)| wanted(r.0)).filter_map(|(_, w)| w.upgrade()).collect(),
            Err(_) => return,
        };
        for realm in realms {
            if realm.is_deferred() || self.owned_ref(realm.id(), idx).is_some() {
                continue;
            }
            let Ok(s) = realm.scope() else { continue };
            let Some(object) = s.lookup_identity(self.node_identity(id)) else { continue };
            let Ok(mut pinned) = self.pinned.try_borrow_mut() else { return };
            pinned.entry((realm.id(), TargetKey::Node(idx))).or_insert_with(|| Persistent::new(&s, object.value()));
        }
    }

    /// Stops keeping node `idx`'s wrappers (of `realm`, or of every world).
    pub(crate) fn unkeep_node(&self, realm: Option<RealmId>, idx: u32) {
        if let Some(entry) = self.node_wrappers.borrow().get(idx as usize) {
            for (r, raw) in entry {
                if realm.is_none_or(|realm| realm.0 == *r) {
                    // SAFETY: a live table entry.
                    if let Some(w) = unsafe { pyro_js::WrapperRef::from_raw(*raw) } {
                        unsafe { w.set_kept(false) };
                    }
                }
            }
        }
    }

    /// The indices of the nodes with a kept wrapper.
    pub(crate) fn kept_nodes(&self) -> Vec<u32> {
        let n = self.node_wrappers.borrow().len() as u32;
        (0..n).filter(|&i| self.node_kept(i)).collect()
    }

    fn unkeep_all_nodes(&self) {
        let n = self.node_wrappers.borrow().len() as u32;
        for i in 0..n {
            self.unkeep_node(None, i);
        }
    }

    /// The document's URL, for a layout engine that loads sub-resources
    /// (`PYRO_GEOMETRY=blitz`).
    pub fn set_base_url(&self, url: &str) {
        self.layout.borrow().set_base_url(url);
    }

    /// The document's network, for a layout engine that loads sub-resources
    /// (`pyro_dom::layout::SubresourceLoader`): set by the embedder before
    /// anything lays the document out.
    pub fn set_subresource_loader(&self, loader: std::sync::Arc<dyn pyro_dom::layout::SubresourceLoader>) {
        self.dom.borrow_mut().set_layout_client(self.document(), loader.document(), loader.bodies());
        self.layout.borrow().set_subresource_loader(loader);
    }

    /// Borrow helper for bindings.
    pub fn with_dom<R>(&self, f: impl FnOnce(&mut Dom) -> R) -> R {
        f(&mut self.dom.borrow_mut())
    }
}

/// pyro: see [`PageDom::set_sheet_response`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SheetResponse {
    pub(crate) generation: u64,
    pub(crate) origin_clean: bool,
}

impl PageDom {
    /// A sheet a `<style>` imported loaded: `CSSImportRule.styleSheet` lists
    /// its rules. pyro: `key` is the import's request (`pyro_dom::cssom::import_key`: the absolute
    /// URL the rule names and its request URL modifiers; a request with other modifiers, which may
    /// have failed its CORS or integrity check, is another), `final_url` the sheet's URL after
    /// redirects, which its own URLs resolve against.
    /// `opaque`: the response was CORS-cross-origin, so the sheet is not origin-clean.
    pub fn provide_imported_sheet(&self, key: &str, final_url: &str, text: &str, opaque: bool) {
        self.imported_sheets.borrow_mut().insert(key.to_owned(), (final_url.to_owned(), text.to_owned(), opaque));
    }

    /// pyro: the style sheet of `node` (a `<link>`) is now a new response's (CSSOM: a new sheet
    /// object; the old one's rule lists are detached), origin-clean or not (its response was
    /// CORS-cross-origin, or a network error's).
    pub fn set_sheet_response(&self, node: NodeId, origin_clean: bool) {
        let mut responses = self.sheet_responses.borrow_mut();
        let generation = responses.get(&node).map_or(1, |r| r.generation + 1);
        responses.insert(node, SheetResponse { generation, origin_clean });
        drop(responses);
        // pyro: the link's new sheet object starts enabled (CSSOM; Chrome).
        crate::css::new_link_sheet(self, node);
    }

    /// pyro: the sheet of `node` (a `<link>`) is the one requested at `href`.
    pub fn set_sheet_href(&self, node: NodeId, href: Option<&str>) {
        match href {
            Some(href) => self.sheet_hrefs.borrow_mut().insert(node, href.to_owned()),
            None => self.sheet_hrefs.borrow_mut().remove(&node),
        };
    }

    /// pyro: the response `node`'s sheet is of now (a `<style>`'s: generation 0, origin-clean).
    pub(crate) fn sheet_response(&self, node: NodeId) -> SheetResponse {
        self.sheet_responses.borrow().get(&node).copied().unwrap_or(SheetResponse { generation: 0, origin_clean: true })
    }
}

/// [`crate::thread_state::reset_thread`]'s part: the child frames waiting for their resize steps
/// are dropped when closed, one still alive is named.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    PENDING_FRAME_RESIZES.with(|p| {
        let mut p = p.borrow_mut();
        p.retain(|page| page.strong_count() > 0);
        (!p.is_empty()).then_some("page::PENDING_FRAME_RESIZES")
    })
}

