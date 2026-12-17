//! Per-page frame registry. No registry borrow may cross JavaScript execution.
use crate::*;
use pyro_dom::NodeId;
use std::cell::{Ref, RefMut};
use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FrameKey {
    pub page: PageId,
    pub child: Option<u64>,
}
impl From<PageId> for FrameKey {
    fn from(page: PageId) -> Self {
        Self { page, child: None }
    }
}
impl From<FrameKey> for PageId {
    fn from(frame: FrameKey) -> Self {
        frame.page
    }
}

pub(crate) enum StateRef<'a, T> {
    Direct(&'a T),
    Shared(Ref<'a, T>),
}
impl<T> Deref for StateRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            Self::Direct(v) => v,
            Self::Shared(v) => v,
        }
    }
}
impl<'a, T> StateRef<'a, T> {
    pub(crate) fn filter_map<U>(self, f: impl FnOnce(&T) -> Option<&U>) -> Option<StateRef<'a, U>> {
        match self {
            Self::Direct(v) => f(v).map(StateRef::Direct),
            Self::Shared(v) => Ref::filter_map(v, f).ok().map(StateRef::Shared),
        }
    }
}
pub(crate) enum StateMut<'a, T> {
    Direct(&'a mut T),
    Shared(RefMut<'a, T>),
}
impl<T> Deref for StateMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self {
            Self::Direct(v) => v,
            Self::Shared(v) => v,
        }
    }
}
impl<T> DerefMut for StateMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        match self {
            Self::Direct(v) => v,
            Self::Shared(v) => v,
        }
    }
}
impl<'a, T> StateMut<'a, T> {
    pub(crate) fn filter_map<U>(self, f: impl FnOnce(&mut T) -> Option<&mut U>) -> Option<StateMut<'a, U>> {
        match self {
            Self::Direct(v) => f(v).map(StateMut::Direct),
            Self::Shared(v) => RefMut::filter_map(v, f).ok().map(StateMut::Shared),
        }
    }
}
pub(crate) type DocumentRef<'a> = StateRef<'a, DocumentState>;
pub(crate) type DocumentMut<'a> = StateMut<'a, DocumentState>;

/// Owned frame metadata: safe to retain while commands execute JavaScript.
#[derive(Clone)]
pub struct FrameInfo {
    pub id: FrameId,
    pub parent: Option<FrameId>,
    pub owner: Option<NodeId>,
    pub url: String,
    pub loader_id: LoaderId,
    pub name: String,
    pub origin: String,
    pub network_idle: NetworkIdle,
    pub dom_content_loaded: bool,
    pub loaded: bool,
    /// The frame shows the error document of a navigation to this URL.
    pub unreachable_url: Option<String>,
}

/// A new top-level context starts with fresh target emulation settings; only
/// the opener's window and screen geometry supplies its initial dimensions.
pub(crate) fn popup_viewport(opener: &pyro_dom::media::Viewport) -> pyro_dom::media::Viewport {
    pyro_dom::media::Viewport {
        width: opener.width,
        height: opener.height,
        screen_width: opener.screen_width,
        screen_height: opener.screen_height,
        ..Default::default()
    }
}

/// Fit the requested desktop window to its screen's available area. Keep the
/// emulated screen independent of the smaller layout viewport of a popup.
pub(crate) fn apply_window_features(
    viewport: &mut pyro_dom::media::Viewport,
    features: pyro_webapi::window_features::WindowFeatures,
) -> (bool, i32, i32) {
    let screen_width = viewport.screen_width.unwrap_or(viewport.width);
    let screen_height = viewport.screen_height.unwrap_or(viewport.height);
    // A headless surface has no native window decoration. Its smallest
    // visible viewport is one CSS pixel, including under device emulation.
    let dimension = |requested: i32, available: u32| (requested.max(1) as u32).min(available);
    if let Some(width) = features.width {
        viewport.screen_width = Some(screen_width);
        viewport.width = dimension(width, screen_width);
    }
    if let Some(height) = features.height {
        viewport.screen_height = Some(screen_height);
        viewport.height = dimension(height, screen_height);
    }
    let position = |requested: Option<i32>, available: u32| {
        (requested.unwrap_or(0).max(0) as u32).min(available) as i32
    };
    (features.is_popup, position(features.left, screen_width), position(features.top, screen_height))
}

#[derive(Clone)]
pub(crate) struct Settings {
    pub local: pyro_webapi::StorageNamespace,
    pub services: Rc<pyro_webapi::ContextServices>,
    pub max_touch_points: u32,
    /// The page's window is minimized: a document made now starts hidden.
    pub window_hidden: bool,
    pub session: pyro_webapi::StorageNamespace,
    pub net: Option<pyro_net::NetClient>,
    pub viewport: pyro_dom::media::Viewport,
    pub window_chrome: (bool, i32, i32),
    pub script_sizable: bool,
    pub user_agent: Option<pyro_webapi::UserAgentOverride>,
    pub extra_headers: pyro_net::http::HeaderMap,
    pub cache_disabled: bool,
    pub bypass_service_worker: bool,
    pub scripts: Vec<InitScript>,
    pub bindings: Vec<crate::Binding>,
}

thread_local! {
    /// A main-world realm created ahead of its page, by this thread's browser
    /// while idle. Realm creation installs ~170 interfaces (about 0.9 ms), so
    /// a connection's first page saves that when the spare is ready.
    static SPARE_REALM: RefCell<Option<Realm>> = const { RefCell::new(None) };
}

/// Creates the spare realm for this thread if none is waiting. `class` is
/// the Window class of the thread's engine.
pub(crate) fn prepare_spare_realm(class: pyro_js::ClassId) -> Result<(), JsError> {
    if SPARE_REALM.with(|s| s.borrow().as_ref().is_some_and(|r| !r.is_disposed())) {
        return Ok(());
    }
    let realm = Engine::create_realm_in_current_thread(RealmOptions {
        name: String::new(),
        global_class: Some(class),
        origin: None,
    })?;
    SPARE_REALM.with(|s| *s.borrow_mut() = Some(realm));
    Ok(())
}

/// Drops this thread's spare realm (engine teardown).
pub(crate) fn has_spare_realm() -> bool {
    SPARE_REALM.with(|s| s.borrow().is_some())
}

pub(crate) fn drop_spare_realm() {
    SPARE_REALM.with(|s| {
        if let Some(r) = s.borrow_mut().take() {
            r.dispose();
        }
    });
}

/// The WindowProxies of one child frame (HTML: one WindowProxy per browsing context). JavaScriptCore's
/// global proxy has one target and does not ask who is reading, so a frame has one proxy for each
/// origin its documents had (`proxy_key`), and exactly one of them reaches the frame's current document:
/// the one of that document's own origin. The others are shielded: retargeted onto a realm whose global
/// answers like a cross-origin Window (`FrameHost::shield_proxy`). A proxy is only ever handed to
/// scripts of the origin it is keyed by (`window_value`: same-origin accessors get the current
/// document's, cross-origin ones their own origin's shielded one), so a holder reaches the document
/// its origin may reach and nothing else, whichever document the frame shows later.
#[derive(Default)]
struct FrameProxies {
    entries: Vec<KeptProxy>,
}

struct KeptProxy {
    /// `proxy_key` of the documents it serves.
    key: String,
    proxy: pyro_js::Persistent,
    /// Targets a shield realm (the frame's current document has another key).
    shielded: bool,
    /// Whether a script other than the document's own was handed it while it reached the frame's document
    /// (`FrameHost::window_value`'s same-origin answer). Only a script that holds it gets it back, shielded,
    /// once the frame is cross-origin to it (`shielded_proxy`): any other reads the stand-in made for it, which
    /// answers every internal method of a cross-origin window (property descriptors, keys, function names)
    /// where the shield's stand-in, the global's prototype, cannot.
    handed: std::cell::Cell<bool>,
}

/// How many origins' proxies one frame keeps; the oldest shielded one is dropped past it (what still holds
/// it stays shielded for good, it is only not handed out again).
const MAX_KEPT_PROXIES: usize = 8;

/// The origin of a frame's document as its WindowProxy is keyed: its origin (a unique one for an opaque
/// origin) and its Document-Isolation-Policy, which makes same-origin documents unable to script each
/// other (`frames_same_origin`).
fn proxy_key(f: &Frame) -> String {
    format!("{}|{}", frame_origin_key(f), isolation_of(f) != 0)
}

/// The global of a realm that stands behind a frame's shielded WindowProxy. It has nothing of the frame:
/// the proxy reaches it, and what it does not have it takes from its prototype, the cross-origin stand-in
/// (`CrossWindow`).
pub(crate) struct WindowShieldData {
    pub(crate) host: std::rc::Weak<FrameHost>,
    pub(crate) target: FrameKey,
}

pub(crate) struct WindowShield;
impl pyro_js::JsClass for WindowShield {
    const NAME: &'static str = "Object";
    type Data = Option<WindowShieldData>;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut pyro_js::ClassDef<Self>) {
        def.not_exposed();
    }
}

/// The child key a child frame's id spells (`{key:032X}`), if it is one.
fn child_of_frame_id(id: &str) -> Option<u64> {
    let hex = id.as_bytes();
    if hex.len() != 32 || !hex.iter().all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b)) {
        return None;
    }
    u64::try_from(u128::from_str_radix(id, 16).ok()?).ok()
}

/// The page and frame a realm's `Window` belongs to, read from the realm's
/// own global data (every frame realm gets it in `make_realm`). Says nothing
/// about whether the frame is still live; see [`Browser::has_live_realm`].
pub fn realm_page(scope: &pyro_js::Scope<'_>) -> Option<PageId> {
    let window = scope.global_data::<Window>()?;
    let key = window.frame_key()?;
    // A prerendered page that was activated is the tab the embedder knows (`prerender.rs`).
    Some(match window.frame_host() {
        Some(host) => crate::reported_page(&host.observer, key.page),
        None => key.page,
    })
}

/// Frame keys of one page without a heap allocation for up to four frames.
pub type FrameKeys = smallvec::SmallVec<[FrameKey; 4]>;

enum InitialIframeLoad {
    Navigate,
    Suppressed,
    Blank { url: url::Url, explicit: bool },
}

pub(crate) type LazyFrameStamp = (((u64, u64, u32, u32), u64), bool, bool);

/// What HTML "process the iframe attributes" fixes for a lazy iframe before its fetch waits for
/// the lazy load check: the `src` resolved against the base URL of then, and the container's
/// referrer policy of then (the request is made then; only the fetch is deferred).
#[derive(Clone, Debug)]
pub(crate) struct LazyFrameRequest {
    pub(crate) url: String,
    pub(crate) referrer_policy: Option<pyro_net::ReferrerPolicy>,
}

struct LingeringWindow {
    origin: String,
    page_dom: std::rc::Weak<pyro_webapi::PageDom>,
    realms: Vec<(Option<String>, pyro_js::WeakRealm)>,
}

pub(crate) struct FrameHost {
    pub children: RefCell<BTreeMap<u64, DocumentState>>,
    pub root: RefCell<Frame>,
    root_nav: Rc<PageNav>,
    pub dom: pyro_dom::parse::DomRef,
    pub(crate) cluster_group: Cell<pyro_webapi::AgentClusterGroup>,
    /// The browsing context group's historical agent cluster key map (HTML § 7.1.4 "obtain a
    /// similar-origin window agent"): per origin, whether its agent cluster is origin-keyed. Shared
    /// by the pages of the group (a popup takes its opener's), as `cluster_group` is.
    origin_keying: RefCell<OriginKeying>,
    /// The Cross-Origin-Opener-Policy of this page's top-level document, which the next top-level
    /// navigation's response is matched against (HTML § 7.1.3 "check if COOP values require a
    /// browsing context group switch"; `Browser::begin_document_with`). A popup's initial
    /// about:blank document has its creator's.
    pub(crate) coop: RefCell<crate::loader::CoopState>,
    pub settings: RefCell<Settings>,
    pub page: PageId,
    pub context: ContextId,
    /// The bodies its documents' layouts load, its context's.
    pub layout_bodies: std::sync::Arc<pyro_dom::layout::SubresourceBodies>,
    pub sched: Scheduler<Browser>,
    pub handle: LoopHandle<Browser>,
    pub observer: ObserverCell,
    pub next: Rc<Cell<u64>>,
    pub started: Instant,
    retired: RefCell<Vec<DocumentState>>,
    lingering: RefCell<std::collections::HashMap<u64, LingeringWindow>>,
    class: Cell<pyro_js::ClassId>,
    pub(crate) focus: RefCell<crate::focus::FocusState>,
    /// The page that opened this one as a popup with its opener kept
    /// (`Browser::adopt_popup`): the top-level window's `opener`.
    pub(crate) opener: RefCell<Option<std::rc::Weak<FrameHost>>>,
    /// For a popup made by `window.open` (`prebuild_popup`): the frame of the opener page whose
    /// document called it, which the popup's `opener` is (a child frame's window, not the top's).
    pub(crate) opener_frame: Cell<Option<FrameKey>>,
    /// Opener set on a child frame by `window.open(url, frameName)` (HTML embedded-opener).
    pub(crate) child_openers: RefCell<std::collections::HashMap<u64, FrameKey>>,
    /// For such a popup, the ticket through which the opener's document
    /// reaches it (its `window.open` result is `event.source` there).
    pub(crate) popup: RefCell<Option<Rc<pyro_webapi::PopupTicket>>>,
    /// For a popup made by `window.open` (`prebuild_popup`): its creator document's secure-context
    /// state when it was made, which its about:blank documents (the initial one, and later ones that
    /// inherit the creator's origin) take as theirs (HTML: a new top-level browsing context's
    /// initial document's environment comes from its creator's), not one computed as top-level.
    pub(crate) creator_secure: Cell<Option<bool>>,
    /// For such a popup, its creator document's CSP when it was made, which its local-scheme
    /// documents inherit (`Browser::local_scheme_csp`).
    pub(crate) creator_csp: RefCell<Option<pyro_webapi::csp::InheritedCsp>>,
    /// The other pages sharing this page's DOM store: the popups it opened, and its opener's group
    /// (a popup takes its opener's store, see `prebuild_popup`). Their realms are siblings of this
    /// page's for node wrappers (`sibling_realms`).
    pub(crate) dom_peers: RefCell<Vec<std::rc::Weak<FrameHost>>>,
    /// Containers whose frame was removed while that frame's document was dispatching its window
    /// `load` (Chrome: re-inserted during that dispatch, the iframe gets a frame that does not navigate).
    pub(crate) quiet_reinserts: RefCell<Vec<(NodeId, std::rc::Weak<pyro_webapi::PageDom>)>>,
    /// Each child frame's WindowProxies (`FrameProxies`): the one of the current document's origin follows the
    /// frame to each next document of that origin (`make_realm`), so that `iframe.contentWindow` stays one
    /// object that follows the frame; those of other origins are shielded.
    window_proxies: RefCell<BTreeMap<u64, FrameProxies>>,
    /// The class of the global of a shield realm (`WindowShield`).
    shield_class: Cell<pyro_js::ClassId>,
    /// `<object>`/`<embed>` elements showing a document that were not being rendered when they
    /// would have got their child navigable (`display: none`): they get it once rendered
    /// ([`FrameHost::connect_rendered_objects`]).
    pending_objects: RefCell<Vec<(FrameKey, LoaderId, NodeId)>>,
    /// `<object>`/`<embed>` elements not fetched because they were not being rendered: fetched
    /// once rendered (`Browser::fetch_rendered_objects`).
    pub(crate) hidden_objects: RefCell<Vec<(FrameKey, NodeId)>>,
    /// Lazy iframes whose navigation waits for the lazy load check (`Browser::resume_lazy_frames`),
    /// each with the parent's observation stamp, `load` state and laziness at its last check.
    pub(crate) lazy_frames: RefCell<Vec<(FrameKey, Option<LazyFrameStamp>)>>,
    /// Loaders of navigations that keep the storage access of the document they replace (Storage
    /// Access API: a frame's own same-origin navigation), with the origin it keeps it for:
    /// `bindings::create` hands the grant to the document that loader commits, if it is of that origin.
    pub(crate) storage_access_carry: RefCell<std::collections::HashMap<String, String>>,
    /// Lazy iframes the check let go, with the ordinal of the attribute processing queued for the
    /// approval: that processing navigates (one queued earlier, by an attribute change, only
    /// refreshes the request).
    pub(crate) lazy_approved: RefCell<Vec<(FrameKey, u64)>>,
    /// The request each deferred lazy iframe fixed when its attributes were processed.
    pub(crate) lazy_requests: RefCell<Vec<(FrameKey, LazyFrameRequest)>>,
    /// Some document of this page was made with `media-playback-while-not-visible` disabled by its
    /// container's `allow`: the checkpoint pass `refresh_media_visibility` has work. Never reset.
    pub(crate) media_policy_frames: Cell<bool>,
    /// The top-level document has rule sets with a rule that waits for a pointer (hover or press
    /// eagerness): what `PageHooks::wants_link_hover` reports. Only a hint: stale-true costs a task per
    /// hover change, never stale-false (set when a rule set is added or removed).
    pub(crate) pointer_rules: Cell<bool>,
    /// Lazy iframes navigated by something else (a link, `location`, a reload) while their
    /// lazy load was pending: HTML clears their lazy load resumption steps, so it never runs.
    pub(crate) lazy_cancelled: RefCell<Vec<FrameKey>>,
    /// The frames whose attribute processing is navigating them now (such a navigation cancels
    /// nothing; another frame's navigation meanwhile still does).
    pub(crate) attribute_navigation: RefCell<Vec<FrameKey>>,
    /// The layout engine's sync stamp when the hidden objects were last checked.
    pub(crate) hidden_checked_at: Cell<Option<(u64, u64, u32, u32)>>,
    /// Snapshotted child frame session histories queued for restoration when a container
    /// document commits via `HistoryHandling::Traverse`, consumed in child creation order.
    pending_child_restores: RefCell<std::collections::HashMap<FrameKey, std::collections::VecDeque<crate::nav::ChildHistorySnapshot>>>,
    /// Cached child-frame snapshots keyed by `FrameKey`, invalidated by `(observation_stamp, client, base, url)` or descendant updates.
    pub(crate) snapshot_cache: RefCell<rustc_hash::FxHashMap<FrameKey, CachedFrameSnapshot>>,
    /// `(main_document_id, owner_node_ids)` from the last full `update_frame_documents_of` sync,
    /// avoiding redundant `FrameDocument` clones and `dom.set_frame_documents` scans on cache hits.
    pub(crate) last_frame_docs_sync: RefCell<Option<(pyro_dom::NodeId, Vec<pyro_dom::NodeId>)>>,
    /// O(1) lookup from container `NodeId` to child frame id.
    owner_index: RefCell<rustc_hash::FxHashMap<NodeId, u64>>,
    /// O(1) lookup from parent `FrameKey` to its direct child ids in insertion/creation order.
    direct_children: RefCell<rustc_hash::FxHashMap<FrameKey, smallvec::SmallVec<[u64; 4]>>>,
    /// O(1) bloom filter + exact hash set of non-empty child frame target names (`window_name_hash`).
    child_name_bloom: Cell<u64>,
    child_name_hashes: RefCell<rustc_hash::FxHashSet<u64>>,
    child_name_cache_dirty: Cell<bool>,
    /// Parent observation stamp when `pending_objects` were last checked for visibility.
    pending_objects_checked_at: Cell<Option<(FrameKey, ((u64, u64, u32, u32), u64))>>,
}

#[derive(Clone)]
pub(crate) struct CachedFrameSnapshot {
    pub(crate) stamp: ((u64, u64, u32, u32), u64),
    pub(crate) client: String,
    pub(crate) base: String,
    pub(crate) url: String,
    pub(crate) document: pyro_dom::FrameDocument,
    pub(crate) animations: Option<std::sync::Arc<pyro_dom::animation::AnimationFrame>>,
    pub(crate) cues: Vec<(u64, String)>,
}
type OriginKeying = Rc<RefCell<std::collections::HashMap<String, bool>>>;

/// A popup page made when `window.open` ran, before the embedder creates the
/// page: its frame tree with the initial about:blank document and realms
/// (HTML creates that document synchronously, so the opener can script it at
/// once). [`Browser::create_page_with`] turns it into the page.
pub(crate) struct PrebuiltPopup {
    pub id: PageId,
    pub host: Rc<FrameHost>,
    pub nav: Rc<PageNav>,
    pub frame: Frame,
}

impl Drop for FrameHost {
    fn drop(&mut self) {
        if self.coop.get_mut().has_reporting() {
            pyro_webapi::coop_reporting_documents(-1);
        }
    }
}

impl FrameHost {
    /// HTML "obtain a similar-origin window agent": the first document of `origin` in the browsing
    /// context group decides whether its agent cluster is origin-keyed (`requested`: it asked with
    /// `Origin-Agent-Cluster: ?1` in a secure context); later documents of the origin keep it.
    pub(crate) fn record_origin_keying(&self, origin: &str, requested: bool) {
        let map = self.origin_keying.borrow().clone();
        map.borrow_mut().entry(origin.to_owned()).or_insert(requested);
    }

    /// Whether `origin`'s agent cluster in this browsing context group is origin-keyed (an origin
    /// no document recorded is site-keyed).
    pub(crate) fn origin_keyed(&self, origin: &str) -> bool {
        let map = self.origin_keying.borrow().clone();
        let keyed = map.borrow().get(origin).copied().unwrap_or(false);
        keyed
    }

    /// Replaces the top-level document's COOP state, keeping the count of documents that name a
    /// COOP reporting endpoint (`pyro_webapi::coop_reporting_documents`) right.
    pub(crate) fn set_coop(&self, new: crate::loader::CoopState) {
        let now = new.has_reporting();
        let before = std::mem::replace(&mut *self.coop.borrow_mut(), new).has_reporting();
        if now != before {
            pyro_webapi::coop_reporting_documents(if now { 1 } else { -1 });
        }
    }

    /// This page's top-level document's COOP value (`unsafe-none` before any committed).
    pub(crate) fn coop_value(&self) -> crate::loader::CoopValue {
        self.coop.borrow().value
    }

    /// Whether navigating this page's top-level frame to a document whose responses (a redirect
    /// chain's, each with the origin that sent it) have these COOPs puts it in a new browsing
    /// context group (HTML "enforce a response's cross-origin opener policy"): each response is
    /// matched against the one before it, the first against the active document's.
    pub(crate) fn coop_requires_switch(&self, responses: &[crate::loader::CoopResponse], initial_blank: bool) -> bool {
        let state = self.coop.borrow();
        let mut active = (state.value, state.origin.as_str());
        let mut initial_blank = initial_blank;
        let mut switch = false;
        for response in responses {
            let (value, origin) = (response.enforced.value, response.origin.as_str());
            switch |= crate::loader::coop_requires_switch(initial_blank, active.0, active.1, value, origin);
            // Past the first response the document being navigated to is no initial about:blank.
            (initial_blank, active) = (false, (value, origin));
        }
        switch
    }

    /// The policies a `javascript:` result (a document with no response of its own) has when it
    /// replaces this page's top-level document: the active document's COOP, matched as a response
    /// from its own origin, so that it stays in the browsing context group and keeps its policy
    /// (HTML "navigate": a `javascript:` URL inherits the active document's cross-origin opener
    /// policy). Empty for an opaque origin, which matches nothing: the caller keeps the state.
    pub(crate) fn coop_inherited(&self, url: &str) -> Vec<crate::loader::CoopResponse> {
        // An opaque origin matches nothing, itself included: that document would leave its own group
        // (the caller then keeps the document's state as it is, `Browser::begin_document_with`).
        if self.coop.borrow().origin == "null" {
            return Vec::new();
        }
        vec![self.coop_state_response(url)]
    }

    /// The active top-level document's policies as a response from its own origin.
    pub(crate) fn coop_state_response(&self, url: &str) -> crate::loader::CoopResponse {
        let state = self.coop.borrow();
        crate::loader::CoopResponse {
            enforced: crate::loader::CoopPolicy { value: state.value, report_to: state.report_to.clone() },
            report_only: state.report_only.clone(),
            origin: state.origin.clone(),
            url: url.to_owned(),
            endpoints: Vec::new(),
        }
    }

    /// Whether the active top-level document is still a popup's initial about:blank one, which has
    /// its creator's policy: not once `document.open()` or `write()` made it a document of its own
    /// (HTML "document open steps"; Chrome crbug 1216244, WPT
    /// coop-same-origin-allow-popups-document-write).
    pub(crate) fn coop_initial_blank(&self, state: &crate::loader::CoopState) -> bool {
        state.initial_blank && self.root_nav.is_initial_blank()
    }

    /// [`Self::coop_initial_blank`] of the state now.
    pub(crate) fn coop_initial_blank_now(&self) -> bool {
        let initial = self.coop.borrow().initial_blank;
        initial && self.root_nav.is_initial_blank()
    }

    /// A top-level document with COOP `value` and `origin` committed. When its navigation needed
    /// a browsing context group switch (`switched`) a popup is cut from its opener, which sees a
    /// closed window from now on, and loses its name (the caller clears the page's own copy):
    /// true then.
    pub(crate) fn coop_committed(&self, value: crate::loader::CoopValue, origin: String, switched: bool) -> bool {
        // (What the popup's creation fixed stays: its virtual group, its initial URL.)
        let (vbcg, initial_popup_url) = {
            let old = self.coop.borrow();
            (old.vbcg, old.initial_popup_url.clone())
        };
        self.set_coop(crate::loader::CoopState { value, origin, initial_blank: false, vbcg, initial_popup_url, ..Default::default() });
        if !switched {
            return false;
        }
        // A popup that kept its opener leaves it (its `window.opener` reads null through the ticket,
        // `PopupTicket::opener_cleared`) and loses its browsing context name; a page nothing
        // else is related to stays as it is.
        let Some(ticket) = self.popup.borrow().clone() else { return false };
        ticket.sever();
        self.root.borrow_mut().name.clear();
        true
    }

    /// Whether a window the document of frame `key` creates must have no opener: it is a child
    /// frame whose origin differs from its top-level document's, which has COOP `same-origin` or
    /// `same-origin-plus-COEP` (a popup of such a frame would otherwise match the top-level
    /// document's policy with another origin's documents).
    pub(crate) fn coop_forces_noopener(&self, key: FrameKey) -> bool {
        use crate::loader::CoopValue;
        // A sandboxed frame with an opaque origin is left to its sandbox (a popup of it gets the
        // sandboxing flags and, with a COOP, no document: `Browser::coop_sandbox_blocks`).
        let opaque = self.with_frame(key, |f| f.origin == "null").unwrap_or(true);
        key.child.is_some()
            && !opaque
            && matches!(self.coop_value(), CoopValue::SameOrigin | CoopValue::SameOriginPlusCoep)
            && !self.same_origin(key, FrameKey::from(self.page))
    }

    /// HTML "obtain a similar-origin window agent": a top-level navigation that switched browsing context
    /// groups (COOP) leaves its old group's agent clusters and origin-keying decisions for fresh ones.
    pub(crate) fn enter_new_browsing_context_group(&self) {
        self.cluster_group.set(pyro_webapi::AgentClusterGroup::default());
        *self.origin_keying.borrow_mut() = Default::default();
    }

    /// Joins `opener`'s browsing context group's key map (a popup adopted with its opener kept).
    pub(crate) fn share_origin_keying(&self, opener: &FrameHost) {
        let map = opener.origin_keying.borrow().clone();
        *self.origin_keying.borrow_mut() = map;
    }

    /// The popup page `window.open` asks for, made now in this page's
    /// context: a top-level frame whose initial about:blank document has the
    /// opener frame's origin and base URL and the session storage copied for
    /// it, with its main-world realm (and the worlds init scripts name).
    pub(crate) fn prebuild_popup(
        self: &Rc<Self>,
        opener: FrameKey,
        session: pyro_webapi::StorageNamespace,
        name: String,
        features: pyro_webapi::window_features::WindowFeatures,
        creator_base_override: Option<&str>,
    ) -> Result<PrebuiltPopup, JsError> {
        let from = self.frame(opener).ok_or(JsError::ContextDestroyed)?;
        let creator_base = creator_base_override.map(str::to_owned).unwrap_or_else(|| {
            self.page_dom(opener)
                .and_then(|d| d.dom.borrow().document_base_url(d.document()).ok().map(str::to_owned))
                .unwrap_or_else(|| from.base_url.clone())
        });
        let creator_secure = crate::window::frame_chain_secure(self, opener, &from.url);
        let id = PageId(self.next() as u32);
        // The initial about:blank document has its creator's policy container, whose CSP `sandbox`
        // directive sandboxes it too (an opaque origin of its own): HTML "initialize the Document
        // object" for a document with a local-scheme URL, WPT sandbox-inherit-to-blank-document-unsandboxed.
        let csp_sandbox = self.page_dom(opener).and_then(|creator| csp_sandbox_of(&pyro_webapi::csp::InheritedCsp::of(&creator)));
        // HTML "popup sandboxing flag set": the creator's flags, unless it allows popups to escape.
        // The initial about:blank document never commits, so they are applied to it here, as the
        // creator may script it (`w.document.write(...)`).
        let propagated = Some(from.sandbox).filter(|s| s.propagates_to_popups);
        let csp_sandbox = match (propagated, csp_sandbox) {
            (Some(a), Some(b)) => Some(Sandbox::from_bits(a.to_bits() | b.to_bits())),
            (a, b) => a.or(b),
        };
        let opaque = csp_sandbox.is_some_and(|flags| flags.opaque);
        let frame = Frame {
            id: FrameId(format!("{:032X}", self.next())),
            parent: None,
            parent_key: None,
            owner: None,
            name,
            names_by_origin: Default::default(),
            base_url: creator_base,
            sandbox: csp_sandbox.unwrap_or_default(),
            fullscreen_container: Default::default(),
            url: "about:blank".into(),
            loader_id: LoaderId(format!("{:032X}", self.next())),
            realms: Vec::new(),
            dom: None,
            document: None,
            page_dom: None,
            network_idle: NetworkIdle::default(),
            origin: if opaque { "null".to_owned() } else { from.origin.clone() },
            opaque_origin: if opaque { self.next() } else { from.opaque_origin },
            dom_content_loaded: false,
            loaded: false,
            unreachable: None,
        };
        let nav = PageNav::new(id, frame.id.clone(), self.sched.clone(), self.observer.clone());
        let mut settings = self.settings.borrow().clone();
        settings.session = session;
        settings.viewport = popup_viewport(&settings.viewport);
        settings.script_sizable = features.sizable;
        settings.window_chrome = apply_window_features(&mut settings.viewport, features);
        settings.user_agent = None;
        settings.extra_headers = Default::default();
        let host = Rc::new(Self {
            children: RefCell::new(BTreeMap::new()),
            root: RefCell::new(frame.clone()),
            root_nav: nav.clone(),
            // The opener's DOM store, as its frames share it: a node of the opener's documents can be
            // adopted into the popup's (`w.document.body.appendChild(node)`), which a store of its
            // own could not hold (HTML: one browsing context group, one event loop).
            dom: self.dom.clone(),
            cluster_group: Cell::new(self.cluster_group.get()),
            origin_keying: RefCell::new(self.origin_keying.borrow().clone()),
            // The initial about:blank document of a popup: its creator's top-level document's
            // policy, with the creator document's origin.
            coop: RefCell::new(crate::loader::CoopState::default()),
            settings: RefCell::new(settings),
            page: id,
            context: self.context,
            layout_bodies: self.layout_bodies.clone(),
            sched: self.sched.clone(),
            handle: self.handle.clone(),
            observer: self.observer.clone(),
            next: self.next.clone(),
            started: self.started,
            retired: RefCell::new(Vec::new()),
            lingering: RefCell::new(std::collections::HashMap::new()),
            class: Cell::new(self.class.get()),
            shield_class: Cell::new(self.shield_class.get()),
            // Its `window.opener` from the start (`Browser::adopt_popup` sets it again).
            opener: RefCell::new(Some(Rc::downgrade(self))),
            opener_frame: Cell::new(Some(opener)),
            child_openers: RefCell::new(std::collections::HashMap::new()),
            popup: RefCell::new(None),
            creator_secure: Cell::new(None),
            creator_csp: RefCell::new(None),
            dom_peers: RefCell::new(Vec::new()),
            quiet_reinserts: RefCell::new(Vec::new()),
            window_proxies: RefCell::new(BTreeMap::new()),
            pending_objects: RefCell::new(Vec::new()),
            hidden_objects: RefCell::new(Vec::new()),
            lazy_frames: RefCell::new(Vec::new()),
            lazy_approved: RefCell::new(Vec::new()),
            storage_access_carry: RefCell::new(Default::default()),
            lazy_requests: RefCell::new(Vec::new()),
            media_policy_frames: Cell::new(false),
            pointer_rules: Cell::new(false),
            lazy_cancelled: RefCell::new(Vec::new()),
            attribute_navigation: RefCell::new(Vec::new()),
            hidden_checked_at: Cell::new(None),
            pending_child_restores: RefCell::default(),
            snapshot_cache: RefCell::default(),
            last_frame_docs_sync: RefCell::new(None),
            owner_index: RefCell::default(),
            direct_children: RefCell::default(),
            child_name_bloom: Cell::new(0),
            child_name_hashes: RefCell::default(),
            child_name_cache_dirty: Cell::new(false),
            pending_objects_checked_at: Cell::new(None),
            focus: RefCell::new(crate::focus::FocusState::new(id)),
        });
        host.creator_secure.set(Some(creator_secure));
        // One DOM store: each reaches the other's realms for node wrappers.
        self.dom_peers.borrow_mut().push(Rc::downgrade(&host));
        host.dom_peers.borrow_mut().push(Rc::downgrade(self));
        let key: FrameKey = id.into();
        let dom = bindings::create(&host, key, "about:blank", &frame.loader_id, true)?;
        // HTML Window reuse: the popup's first same-origin document keeps this Window (what the
        // opener put on it, `w.addEventListener("load", …)` included), as an iframe's does.
        dom.set_reusable_window(true);
        // CSP: its initial about:blank document, and the local-scheme documents it loads later
        // (`window.open` of a `blob:` or `javascript:` URL), have its creator's policies.
        if let Some(creator) = self.page_dom(opener) {
            let inherited = pyro_webapi::csp::InheritedCsp::of(&creator);
            inherited.apply(&dom);
            if !opaque && from.origin != "null" {
                dom.share_document_domain(&creator);
            }
            dom.set_document_isolation(creator.document_isolation());
            dom.inherit_initial_referrer(&creator);
            *host.creator_csp.borrow_mut() = Some(inherited);
            let creator_url = creator.client_referrer().map(|u| u.to_string());
            dom.set_document_referrer(
                creator_url.as_deref(),
                pyro_net::ReferrerPolicy::UnsafeUrl,
                Some(creator.referrer_policy()),
            );
        }
        // HTML "check if COOP values require a browsing context group switch": the popup's initial
        // about:blank document has the opener TOP-LEVEL document's policy, and a popup keeps its
        // opener only when its response is same-origin with both that document and the frame that
        // called `window.open` (Chrome severs a popup of a child frame that is not same-origin with
        // its top-level document, whatever the popup's own origin). An opaque origin matches nothing.
        let from_top = opener.child.is_none() || self.with_frame(FrameKey::from(self.page), |top| top.origin == from.origin).unwrap_or(false);
        let coop_origin = if from_top { from.origin.clone() } else { "null".to_owned() };
        host.set_coop(self.coop_for_popup(coop_origin));
        if let Some(creator) = self.page_dom(opener) {
            let coop_coep_isolated = creator.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone
                && host.coop_value() == crate::loader::CoopValue::SameOriginPlusCoep;
            host.apply_document_isolation(
                key,
                &dom,
                creator.document_isolation(),
                coop_coep_isolated,
                creator_secure,
                creator_secure,
            );
        }
        // Nothing loads into it: it is complete as made (as in browsers).
        dom.set_ready_state(dom.document(), "complete");
        nav.commit_document("about:blank", HistoryHandling::Replace, Some((host.dom.clone(), dom.document())));
        nav.set_page_dom(&dom);
        {
            let mut root = host.root.borrow_mut();
            root.dom = Some(host.dom.clone());
            root.document = Some(dom.document());
            root.page_dom = Some(dom);
        }
        let scripts = host.settings.borrow().scripts.clone();
        let mut worlds = vec![None];
        for script in scripts {
            if script.world.is_some() && !worlds.contains(&script.world) {
                worlds.push(script.world);
            }
        }
        for world in worlds {
            host.make_realm(key, nav.clone(), world)?;
        }
        let frame = host.root.borrow().clone();
        Ok(PrebuiltPopup { id, host, nav, frame })
    }

    pub fn new(browser: &Browser, page: PageId, context: ContextId, root: Frame, nav: Rc<PageNav>) -> Rc<Self> {
        let state = browser.contexts.iter().find(|c| c.id == context).expect("context");
        let (local, services) = (state.local_storage.clone(), state.services.clone());
        let layout_bodies = state.layout_bodies.clone();
        Rc::new(Self {
            children: RefCell::new(BTreeMap::new()),
            root: RefCell::new(root),
            root_nav: nav,
            dom: Rc::new(RefCell::new(pyro_dom::Dom::new())),
            cluster_group: Cell::default(),
            origin_keying: RefCell::default(),
            coop: RefCell::default(),
            settings: RefCell::new(Settings {
                local,
                services,
                max_touch_points: 0,
                window_hidden: false,
                session: Default::default(),
                net: browser.context_net(context).cloned(),
                viewport: Default::default(),
                window_chrome: Default::default(),
                script_sizable: false,
                user_agent: None,
                extra_headers: Default::default(),
                cache_disabled: false,
                bypass_service_worker: false,
                scripts: Vec::new(),
                bindings: Vec::new(),
            }),
            page,
            context,
            layout_bodies,
            sched: browser.sched.clone(),
            handle: browser.handle.clone(),
            observer: browser.observer.clone(),
            next: browser.next_id.clone(),
            started: browser.started,
            retired: RefCell::new(Vec::new()),
            lingering: RefCell::new(std::collections::HashMap::new()),
            class: Cell::new(browser.engine.register::<Window>()),
            shield_class: Cell::new(browser.engine.register::<WindowShield>()),
            opener: RefCell::new(None),
            opener_frame: Cell::new(None),
            child_openers: RefCell::new(std::collections::HashMap::new()),
            popup: RefCell::new(None),
            creator_secure: Cell::new(None),
            creator_csp: RefCell::new(None),
            dom_peers: RefCell::new(Vec::new()),
            quiet_reinserts: RefCell::new(Vec::new()),
            window_proxies: RefCell::new(BTreeMap::new()),
            pending_objects: RefCell::new(Vec::new()),
            hidden_objects: RefCell::new(Vec::new()),
            lazy_frames: RefCell::new(Vec::new()),
            lazy_approved: RefCell::new(Vec::new()),
            storage_access_carry: RefCell::new(Default::default()),
            lazy_requests: RefCell::new(Vec::new()),
            media_policy_frames: Cell::new(false),
            pointer_rules: Cell::new(false),
            lazy_cancelled: RefCell::new(Vec::new()),
            attribute_navigation: RefCell::new(Vec::new()),
            hidden_checked_at: Cell::new(None),
            pending_child_restores: RefCell::default(),
            snapshot_cache: RefCell::default(),
            last_frame_docs_sync: RefCell::new(None),
            owner_index: RefCell::default(),
            direct_children: RefCell::default(),
            child_name_bloom: Cell::new(0),
            child_name_hashes: RefCell::default(),
            child_name_cache_dirty: Cell::new(false),
            pending_objects_checked_at: Cell::new(None),
            focus: RefCell::new(crate::focus::FocusState::new(page)),
        })
    }
    fn next(&self) -> u64 {
        let id = self.next.get();
        self.next.set(id + 1);
        id
    }
    pub fn frame(&self, key: FrameKey) -> Option<Frame> {
        self.with_frame(key, Frame::clone)
    }
    /// Reads a frame without cloning it. `f` must not touch this host.
    pub fn with_frame<R>(&self, key: FrameKey, f: impl FnOnce(&Frame) -> R) -> Option<R> {
        match key.child {
            None => Some(f(&self.root.borrow())),
            Some(id) => self.children.borrow().get(&id).map(|d| f(&d.main_frame)),
        }
    }
    /// Whether `key` refers to a live frame in this host (O(1), zero clone).
    #[inline]
    pub(crate) fn has_frame(&self, key: FrameKey) -> bool {
        match key.child {
            None => true,
            Some(id) => self.children.borrow().contains_key(&id),
        }
    }
    /// Whether this host has pending host-level checkpoint work (media policy, pending/hidden objects,
    /// lazy frames, or DOM-store peers).
    #[inline]
    pub(crate) fn has_pending_checkpoint_work(&self) -> bool {
        self.media_policy_frames.get()
            || !self.pending_objects.borrow().is_empty()
            || !self.hidden_objects.borrow().is_empty()
            || !self.lazy_frames.borrow().is_empty()
            || !self.dom_peers.borrow().is_empty()
    }
    /// The frame's document bindings, if any (an `Rc` clone, not a `Frame` clone).
    pub fn page_dom(&self, key: FrameKey) -> Option<Rc<pyro_webapi::PageDom>> {
        self.with_frame(key, |f| f.page_dom.clone()).flatten()
    }
    /// The checkpoint pass of iframe media pausing (WICG iframe-media-pausing): for each document
    /// whose permissions policy disables `media-playback-while-not-visible`, notices its frame
    /// becoming rendered or not rendered. One `Cell` read for a page without such a frame.
    pub(crate) fn refresh_media_visibility(&self) {
        if !self.media_policy_frames.get() {
            return;
        }
        for key in self.keys() {
            if let Some(page) = self.page_dom(key) {
                pyro_webapi::media::refresh_frame_rendered(&page);
            }
        }
    }
    /// Whether this page has any child frames.
    pub fn has_children(&self) -> bool {
        !self.children.borrow().is_empty()
    }
    /// Whether frame `key` has any direct child frames (O(1)).
    pub(crate) fn has_direct_children(&self, key: FrameKey) -> bool {
        !self.children.borrow().is_empty() && self.direct_children.borrow().contains_key(&key)
    }
    #[inline]
    fn child_name_bloom_mask(hash: u64) -> u64 {
        (1u64 << (hash & 63)) | (1u64 << ((hash >> 6) & 63))
    }
    #[inline]
    pub(crate) fn note_child_name(&self, name: &str) {
        if !name.is_empty() && !self.child_name_cache_dirty.get() {
            let h = pyro_dom::window_name_hash(name.encode_utf16());
            self.child_name_bloom.set(self.child_name_bloom.get() | Self::child_name_bloom_mask(h));
            self.child_name_hashes.borrow_mut().insert(h);
        }
    }
    #[inline]
    pub(crate) fn invalidate_child_name_cache(&self) {
        self.child_name_cache_dirty.set(true);
    }
    #[cold]
    fn rebuild_child_name_cache(&self) -> u64 {
        let mut bloom = 0u64;
        let mut hashes = self.child_name_hashes.borrow_mut();
        hashes.clear();
        for d in self.children.borrow().values() {
            if !d.main_frame.name.is_empty() {
                let h = pyro_dom::window_name_hash(d.main_frame.name.encode_utf16());
                bloom |= Self::child_name_bloom_mask(h);
                hashes.insert(h);
            }
        }
        self.child_name_bloom.set(bloom);
        self.child_name_cache_dirty.set(false);
        bloom
    }
    #[inline]
    pub(crate) fn child_name_may_exist(&self, hash: u64) -> bool {
        let bloom = if self.child_name_cache_dirty.get() {
            self.rebuild_child_name_cache()
        } else {
            self.child_name_bloom.get()
        };
        if bloom == 0 {
            return false;
        }
        let mask = Self::child_name_bloom_mask(hash);
        if (bloom & mask) != mask {
            return false;
        }
        self.child_name_hashes.borrow().contains(&hash)
    }
    /// Removes all child frames (for BFCache parking) and clears the auxiliary indices.
    pub(crate) fn take_children(&self) -> BTreeMap<u64, DocumentState> {
        self.owner_index.borrow_mut().clear();
        self.direct_children.borrow_mut().clear();
        self.child_name_bloom.set(0);
        self.child_name_hashes.borrow_mut().clear();
        self.child_name_cache_dirty.set(false);
        *self.last_frame_docs_sync.borrow_mut() = None;
        std::mem::take(&mut *self.children.borrow_mut())
    }
    /// Restores parked child frames (from BFCache) and rebuilds the auxiliary indices.
    pub(crate) fn restore_children(&self, restored: BTreeMap<u64, DocumentState>) {
        let mut owners = self.owner_index.borrow_mut();
        let mut by_parent = self.direct_children.borrow_mut();
        owners.clear();
        by_parent.clear();
        for (&id, d) in &restored {
            if let Some(owner) = d.main_frame.owner {
                owners.insert(owner, id);
            }
            if let Some(parent) = d.main_frame.parent_key {
                by_parent.entry(parent).or_default().push(id);
            }
        }
        drop(owners);
        drop(by_parent);
        *self.children.borrow_mut() = restored;
        self.child_name_cache_dirty.set(true);
    }
    pub fn key(&self, id: &FrameId) -> Option<FrameKey> {
        self.key_of(&id.0)
    }
    /// [`FrameHost::key`] for an id given as text.
    pub fn key_of(&self, id: &str) -> Option<FrameKey> {
        if self.root.borrow().id.0 == id {
            return Some(self.page.into());
        }
        // A child frame's id is its key in hex (`attach`): no search.
        let child = child_of_frame_id(id)?;
        let found = self.children.borrow().get(&child).is_some_and(|d| d.main_frame.id.0 == id);
        found.then_some(FrameKey { page: self.page, child: Some(child) })
    }
    /// Root first, then child frames. Inline for the common single-frame
    /// page: this runs several times per checkpoint.
    pub fn keys(&self) -> FrameKeys {
        std::iter::once(self.page.into())
            .chain(self.children.borrow().keys().map(|id| FrameKey { page: self.page, child: Some(*id) }))
            .collect()
    }
    pub fn owner(&self, node: NodeId) -> Option<FrameKey> {
        self.owner_index.borrow().get(&node).map(|&id| FrameKey { page: self.page, child: Some(id) })
    }
    /// Finds the host and key owning the child frame for container `node`, checking
    /// this host first and then sibling pages sharing its `Dom` (`dom_group`).
    pub(crate) fn owner_in_group(self: &Rc<Self>, node: NodeId) -> Option<(Rc<FrameHost>, FrameKey)> {
        if let Some(key) = self.owner(node) {
            return Some((self.clone(), key));
        }
        for peer in self.dom_group() {
            if let Some(key) = peer.owner(node) {
                return Some((peer, key));
            }
        }
        None
    }
    fn emit(&self, event: PageEvent) {
        emit_to(&self.observer, self.page, &event);
    }
    pub fn matches(&self, key: FrameKey, loader: &LoaderId) -> bool {
        self.with_frame(key, |f| f.loader_id == *loader).unwrap_or(false)
    }
    /// The session history of the frame `key`.
    pub(crate) fn nav(&self, key: FrameKey) -> Option<Rc<PageNav>> {
        match key.child {
            None => Some(self.root_nav.clone()),
            Some(id) => self.children.borrow().get(&id).map(|child| child.nav.clone()),
        }
    }
    pub fn make_realm(
        self: &Rc<Self>,
        key: FrameKey,
        nav: Rc<PageNav>,
        world: Option<String>,
    ) -> Result<Realm, JsError> {
        let (frame_id, frame_origin, proxy_key, dom) = self
            .with_frame(key, |f| (f.id.clone(), f.origin.clone(), proxy_key(f), f.page_dom.clone()))
            .ok_or(JsError::ContextDestroyed)?;
        let dom = dom.ok_or(JsError::ContextDestroyed)?;
        let class = self.window_class();
        let (scripts, bindings) = {
            let settings = self.settings.borrow();
            let scripts: Vec<InitScript> = settings.scripts.iter().filter(|s| s.world == world).cloned().collect();
            let bindings: Vec<Binding> =
                settings.bindings.iter().filter(|b| b.applies_to(world.as_deref())).cloned().collect();
            (scripts, bindings)
        };
        let options = RealmOptions {
            name: world.clone().unwrap_or_default(),
            global_class: Some(class),
            origin: Some(frame_origin.clone()),
        };
        // A realm that nothing fills when its document is made (no init script with any source,
        // no binding) is made when first entered — for isolated worlds, top-level frames, AND
        // child frames. Deferring child-frame realms avoids creating a full JS realm (~1.0-1.3ms)
        // for initial about:blank and scriptless/untouched iframes until script runs or
        // `contentWindow`/`contentDocument` is accessed.
        // If a spare main-world realm was already prepared while this thread was idle
        // (`prepare_spare_realm`), consume it on non-initial-blank top-level navigations instead
        // of leaving it unused and paying a cold realm creation on the first script.
        let has_warm_spare = world.is_none()
            && key.child.is_none()
            && !nav.is_initial_blank()
            && SPARE_REALM.with(|s| s.borrow().as_ref().is_some_and(|r| !r.is_disposed()));
        let has_kept_same_origin_proxy = world.is_none()
            && key.child.is_some_and(|child| {
                self.window_proxies
                    .borrow()
                    .get(&child)
                    .is_some_and(|kept| kept.entries.iter().any(|e| e.key == proxy_key))
            });
        let deferred = !has_warm_spare
            && !has_kept_same_origin_proxy
            && bindings.is_empty()
            && scripts.iter().all(|script| script.source.trim().is_empty());
        if deferred {
            if world.is_none() {
                if let Some(child) = key.child {
                    // Any previously materialized proxy of another origin for this child frame
                    // must be shielded immediately on navigation commit, even before this new
                    // document's realm is materialized.
                    self.shield_other_proxies(child, &proxy_key)?;
                    if nav.is_initial_blank() {
                        dom.set_reusable_window(true);
                    }
                }
            }
            let host = Rc::downgrade(self);
            let (setup_nav, setup_dom, setup_world, setup_proxy_key) =
                (nav, dom.clone(), world.clone(), proxy_key);
            let setup: pyro_js::DeferredSetup = Box::new(move |realm: &Realm| {
                let host = host.upgrade().ok_or(JsError::ContextDestroyed)?;
                if setup_world.is_none() {
                    if let Some(child) = key.child {
                        host.keep_window_proxy(child, realm, setup_proxy_key.clone())?;
                    }
                }
                host.setup_realm(realm, key, setup_nav, &setup_dom)?;
                host.finish_realm(realm, key, &setup_world, &[], &[])
            });
            let realm = Engine::defer_realm_in_current_thread(options, setup)?;
            if world.is_none() {
                dom.register_realm(&realm);
            }
            self.push_realm(key, world.clone(), &realm)?;
            self.emit(PageEvent::RealmCreated { frame_id, realm: realm.id(), world, origin: frame_origin });
            return Ok(realm);
        }
        // A main-world realm prepared while this thread was idle (see
        // `prepare_spare_realm`) only needs its origin; otherwise build one.
        let spare = if world.is_none() { SPARE_REALM.with(|s| s.borrow_mut().take()) } else { None };
        let realm = match spare.filter(|r| !r.is_disposed()) {
            Some(realm) => {
                realm.set_origin(Some(frame_origin.clone()));
                realm
            }
            None => Engine::create_realm_in_current_thread(options)?,
        };
        if world.is_none() {
            if let Some(child) = key.child {
                self.keep_window_proxy(child, &realm, proxy_key)?;
                // An iframe's initial about:blank Window: its first
                // same-origin document reuses it (`reuse_realm`).
                if nav.is_initial_blank() {
                    dom.set_reusable_window(true);
                }
            }
        }
        self.setup_realm(&realm, key, nav, &dom)?;
        self.push_realm(key, world.clone(), &realm)?;
        self.finish_realm(&realm, key, &world, &bindings, &scripts)?;
        self.emit(PageEvent::RealmCreated { frame_id, realm: realm.id(), world, origin: frame_origin });
        Ok(realm)
    }
    /// HTML Window reuse: the main-world `realm` of the frame's initial
    /// about:blank document becomes the realm of its new document (already
    /// committed, same origin), whose Window target it took over
    /// (`pyro_webapi::adopt_window`). What script put on the window (its
    /// expandos, listeners, `onload`) stays; the bindings, frame indices and
    /// init scripts are set up for the new document as for a new realm.
    pub(crate) fn reuse_realm(self: &Rc<Self>, key: FrameKey, nav: Rc<PageNav>, realm: &Realm) -> Result<(), JsError> {
        let frame = self.frame(key).ok_or(JsError::ContextDestroyed)?;
        let dom = frame.page_dom.ok_or(JsError::ContextDestroyed)?;
        let scripts: Vec<InitScript> =
            self.settings.borrow().scripts.iter().filter(|s| s.world.is_none()).cloned().collect();
        let data = WindowData::for_frame(self.sched.clone(), nav, &dom, Rc::downgrade(self), key);
        {
            let scope = realm.scope()?;
            let old = scope.global_data::<Window>().ok_or(JsError::ContextDestroyed)?;
            old.hand_over(&data);
        }
        realm.replace_global_data::<Window>(data)?;
        realm.set_origin(Some(frame.origin.clone()));
        {
            let _setup = realm.setup_without_watchdog();
            let scope = realm.scope()?;
            pyro_webapi::rebind_window(&scope, dom.clone())?;
            // Per document, not per Window: a new History object.
            scope.forget_identity(pyro_js::IdentityKey(window::KEY_HISTORY, 0));
        }
        loader::install_module_fetcher(self.sched.clone(), key, realm);
        self.push_realm(key, None, realm)?;
        // Bindings stay installed on the global; init scripts run again.
        self.finish_realm(realm, key, &None, &[], &scripts)?;
        // A top-level frame's navigation clears its execution contexts for automation clients
        // (CDP `Runtime.executionContextsCleared`): the kept realm is announced again as the new
        // document's. A child frame's contexts are not cleared.
        if key.child.is_none() {
            self.emit(PageEvent::RealmCreated {
                frame_id: frame.id,
                realm: realm.id(),
                world: None,
                origin: frame.origin,
            });
        }
        Ok(())
    }
    /// WindowProxy per browsing context (HTML "WindowProxy"): the main-world realm `realm` of child frame
    /// `child`, a document of origin `key` (`proxy_key`), becomes what the frame's proxy of that origin reaches.
    /// The frame's proxy of that origin, if it had one (the frame was of this origin before), is adopted by
    /// the realm, so `iframe.contentWindow` stays one object for the scripts of that origin and reaches the
    /// new document again; the realm's own proxy is the origin's otherwise. The proxy of the origin the
    /// frame came from is shielded (`shield_proxy`): the new document must not be reachable through it, and
    /// scripts of the old origin keep one object that now answers as a cross-origin window.
    /// Shields any unshielded proxies of other origins for `child` when a new document commits
    /// with a deferred realm (so no new proxy is created yet, but old-origin proxies must stop
    /// reaching the old document immediately).
    fn shield_other_proxies(self: &Rc<Self>, child: u64, key: &str) -> Result<(), JsError> {
        if !Realm::can_adopt_global_proxy() {
            return Ok(());
        }
        let has_unshielded_other = self.window_proxies.borrow().get(&child).is_some_and(|kept| {
            kept.entries.iter().any(|e| e.key != key && !e.shielded)
        });
        if !has_unshielded_other {
            return Ok(());
        }
        let Some(mut kept) = self.window_proxies.borrow_mut().remove(&child) else {
            return Ok(());
        };
        let result = (|| {
            if !Realm::can_set_global_chain() {
                kept.entries.retain(|e| e.key == key);
                return Ok(());
            }
            let mut at = 0;
            while at < kept.entries.len() {
                if kept.entries[at].key == key || kept.entries[at].shielded {
                    at += 1;
                    continue;
                }
                self.shield_proxy(child, &kept.entries[at])?;
                if kept.entries[at].key.starts_with("opaque:") {
                    kept.entries.remove(at);
                    continue;
                }
                kept.entries[at].shielded = true;
                at += 1;
            }
            while kept.entries.len() > MAX_KEPT_PROXIES {
                match kept.entries.iter().position(|e| e.shielded) {
                    Some(oldest) => {
                        kept.entries.remove(oldest);
                    }
                    None => break,
                }
            }
            Ok(())
        })();
        self.window_proxies.borrow_mut().insert(child, kept);
        result
    }
    fn keep_window_proxy(self: &Rc<Self>, child: u64, realm: &Realm, key: String) -> Result<(), JsError> {
        if !Realm::can_adopt_global_proxy() {
            return Ok(());
        }
        // Out of the map while JavaScript runs (creating a shield realm runs script).
        let mut kept = self.window_proxies.borrow_mut().remove(&child).unwrap_or_default();
        let result = self.keep_window_proxy_in(&mut kept, child, realm, key);
        self.window_proxies.borrow_mut().insert(child, kept);
        result
    }
    fn keep_window_proxy_in(
        self: &Rc<Self>,
        kept: &mut FrameProxies,
        child: u64,
        realm: &Realm,
        key: String,
    ) -> Result<(), JsError> {
        let own = || -> Result<pyro_js::Persistent, JsError> {
            let scope = realm.scope()?;
            Ok(pyro_js::Persistent::new(&scope, scope.global().value()))
        };
        // The proxy of the new document's origin: adopted when the frame had one, else the realm's own. Entries
        // stay in order of use (the last is the present one's), so that what is dropped past the cap is the shield
        // whose origin the frame visited least recently.
        match kept.entries.iter().position(|e| e.key == key) {
            Some(at) => match realm.adopt_global_proxy(&kept.entries[at].proxy) {
                Ok(true) => {
                    kept.entries[at].shielded = false;
                    let used = kept.entries.remove(at);
                    kept.entries.push(used);
                }
                // Not adoptable (not a proxy of this engine): the holders keep what they have, which no
                // longer reaches the frame, and the realm's own proxy serves the origin from now on.
                Ok(false) | Err(_) => {
                    let proxy = own()?;
                    kept.entries[at] = KeptProxy { key: key.clone(), proxy, shielded: false, handed: Default::default() };
                }
            },
            None => kept.entries.push(KeptProxy { key: key.clone(), proxy: own()?, shielded: false, handed: Default::default() }),
        }
        // Without the chain call (patch 0041) nothing can stand behind a proxy: the proxies of other origins are let
        // go still reaching the document they last reached (a holder of one reads the old document it was
        // entitled to, never this one), and the frame has the proxy of this origin only.
        if !Realm::can_set_global_chain() {
            kept.entries.retain(|e| e.key == key);
            return Ok(());
        }
        // Every other proxy that still reaches a document of this frame is retargeted before the new
        // document runs anything: a proxy of the origin the frame left now reaches the shield.
        let mut at = 0;
        while at < kept.entries.len() {
            if kept.entries[at].key == key || kept.entries[at].shielded {
                at += 1;
                continue;
            }
            self.shield_proxy(child, &kept.entries[at])?;
            // An opaque origin is its document's alone and no later document has it: nothing can adopt
            // that proxy again, and no script of another origin is its holder.
            if kept.entries[at].key.starts_with("opaque:") {
                kept.entries.remove(at);
                continue;
            }
            kept.entries[at].shielded = true;
            at += 1;
        }
        while kept.entries.len() > MAX_KEPT_PROXIES {
            match kept.entries.iter().position(|e| e.shielded) {
                Some(oldest) => {
                    kept.entries.remove(oldest);
                }
                None => break,
            }
        }
        Ok(())
    }
    /// Retargets the frame's proxy `kept` onto a new shield realm: a realm whose global has nothing of the
    /// frame and inherits from a cross-origin stand-in (`CrossWindow`) of the frame's window for the origin of
    /// `kept`, so a holder reads what a cross-origin window shows and gets a SecurityError for the rest.
    fn shield_proxy(self: &Rc<Self>, child: u64, kept: &KeptProxy) -> Result<(), JsError> {
        let shield = Engine::create_realm_in_current_thread(RealmOptions {
            name: "shield".into(),
            global_class: Some(self.shield_class.get()),
            origin: None,
        })?;
        shield.set_global_data::<WindowShield>(Some(WindowShieldData {
            host: Rc::downgrade(self),
            target: FrameKey { page: self.page, child: Some(child) },
        }))?;
        shield.set_may_be_cross_origin(true);
        // The shield lives as long as the proxy that reaches it: it lingers, and the stand-in in its global's chain
        // holds the realm's roots (a hidden property of it: not a property of the global, which a holder of the
        // proxy lists), so the engine disposes it after a collection finds both dead. (The realm lingers before the
        // stand-in is its global's prototype: from then on every name is refused, the lingering realm's own
        // bookkeeping included.)
        {
            let scope = shield.scope()?;
            let face = scope.wrap::<CrossWindow>(shield_data(self, child, &kept.key), None)?;
            if !shield.linger_in(face) {
                return Err(JsError::ContextDestroyed);
            }
            // The shield holds no code of its own: nothing in it compiles a string, whatever page reaches one of its
            // functions (`Function`, the generator and async constructors, `eval`).
            // (A JavaScriptCore without the switch, patch 0035, has none to set: the shield is made all the same, as what
            // keeps a cross-origin holder from the frame's document is the shield, and only this refusal is skipped. It
            // must never fail the navigation that makes the shield. On such a build a holder can still compile a string
            // through one of the shield's functions, its own page policy notwithstanding: nothing of another document is
            // reachable that way, the code sees the shield alone. With the switch, a refusal to set it is an error: the
            // shield would compile.)
            if Realm::can_deny_string_compilation() && !shield.deny_string_compilation() {
                return Err(JsError::Unsupported(&"a shielded WindowProxy (string compilation switch)"));
            }
            let object_proto = scope
                .global()
                .get("Object")?
                .as_object()
                .and_then(|o| o.get("prototype").ok())
                .and_then(|p| p.as_object())
                .ok_or(JsError::ContextDestroyed)?;
            if !shield.set_global_chain(face, object_proto)? {
                return Err(JsError::Unsupported(&"a shielded WindowProxy (JSGlobalContextSetNamedPropertiesChain)"));
            }
            // HTML CrossOriginProperties as own properties of the global: what [[GetOwnProperty]] and
            // [[OwnPropertyKeys]] report of a cross-origin Window, the same functions on every read. (An
            // assignment never reaches the stand-in, the global takes it as an own property: `location` is
            // what a cross-origin window lets script set, as an own accessor that navigates the frame.)
            let object = scope.global().get("Object")?.as_object().ok_or(JsError::ContextDestroyed)?;
            let define = object.get("defineProperty")?.as_object().ok_or(JsError::ContextDestroyed)?;
            let weak = Rc::downgrade(self);
            let read = |name: &'static str| {
                let (weak, key) = (weak.clone(), kept.key.clone());
                scope.function(name, move |s, _, _| {
                    let host = weak.upgrade().ok_or(JsError::ContextDestroyed)?;
                    let data = shield_data(&host, child, &key);
                    Ok(holder_read(s, &data, Key::Name(name))?.unwrap_or_else(|| s.undefined()))
                })
            };
            for (name, length) in [("close", 0.0), ("focus", 0.0), ("blur", 0.0), ("postMessage", 1.0)] {
                let (weak, key) = (weak.clone(), kept.key.clone());
                let method = scope.function(name, move |s, _, args| {
                    let host = weak.upgrade().ok_or(JsError::ContextDestroyed)?;
                    let data = shield_data(&host, child, &key);
                    let args: Vec<_> = args.iter().collect();
                    // The reader's own function, called in the reader's realm (so that it is the reader that
                    // sends, whatever realm the call came through).
                    let function = holder_read(s, &data, Key::Name(name))?.and_then(|f| f.as_object()).ok_or(JsError::ContextDestroyed)?;
                    // Called with the reader's realm entered, so that it is the reader that sends.
                    Ok(function.call(None, &args)?)
                })?;
                let length_descriptor = scope.object();
                length_descriptor.set("value", scope.number(length))?;
                length_descriptor.set("configurable", scope.boolean(true))?;
                define.call(None, &[method.value(), scope.string("length"), length_descriptor.value()])?;
                let descriptor = scope.object();
                descriptor.set("value", method.value())?;
                descriptor.set("writable", scope.boolean(false))?;
                descriptor.set("enumerable", scope.boolean(false))?;
                descriptor.set("configurable", scope.boolean(true))?;
                define.call(None, &[scope.global().value(), scope.string(name), descriptor.value()])?;
            }
            for name in ["window", "self", "frames", "length", "top", "opener", "parent", "closed", "location"] {
                let descriptor = scope.object();
                descriptor.set("get", read(name)?.value())?;
                if name == "location" {
                    let (weak, key) = (weak.clone(), kept.key.clone());
                    let setter = scope.function("location", move |s, _, a| {
                        let host = weak.upgrade().ok_or(JsError::ContextDestroyed)?;
                        let data = shield_data(&host, child, &key);
                        data.source_of(&host).map_err(|()| JsError::dom("SecurityError", "Blocked cross-origin frame write"))?;
                        let location = cross_location(s, &data, &host)?;
                        let location = s.unwrap::<CrossLocation>(location).ok_or(JsError::ContextDestroyed)?;
                        location.navigate(a.get(0), false)?;
                        Ok(s.undefined())
                    })?;
                    descriptor.set("set", setter.value())?;
                }
                descriptor.set("enumerable", scope.boolean(false))?;
                descriptor.set("configurable", scope.boolean(true))?;
                define.call(None, &[scope.global().value(), scope.string(name), descriptor.value()])?;
            }
            // Nothing of the host's own interfaces is the window's to show: they go, so that a name the global does
            // not have is the stand-in's to refuse. What stays is what the realm's old scripts and natives look up by
            // name through the same proxy (the ECMAScript builtins, and `DOMException`, which errors made by natives
            // are made from), minus the ones that run code (`eval`, `Function`, `WebAssembly`). `undefined`, `NaN`,
            // `Infinity` and `globalThis` cannot be deleted at all.
            const SHIELD_KEEP: &[&str] = &[
                "AggregateError", "Array", "ArrayBuffer", "AsyncDisposableStack", "Atomics",
                "BigInt", "BigInt64Array", "BigUint64Array", "Boolean", "DOMException",
                "DataView", "Date", "DisposableStack", "Error", "EvalError", "FinalizationRegistry",
                "Float16Array", "Float32Array", "Float64Array", "Int16Array", "Int32Array",
                "Int8Array", "Intl", "Iterator", "JSON", "Map", "Math", "Number", "Object",
                "Promise", "Proxy", "RangeError", "ReferenceError", "Reflect", "RegExp", "Set",
                "SharedArrayBuffer", "String", "SuppressedError", "Symbol", "SyntaxError",
                "Temporal", "TypeError", "URIError", "Uint16Array", "Uint32Array", "Uint8Array",
                "Uint8ClampedArray", "WeakMap", "WeakRef", "WeakSet", "blur", "close", "closed",
                "decodeURI", "decodeURIComponent", "encodeURI", "encodeURIComponent", "escape",
                "focus", "frames", "isFinite", "isNaN", "length", "location", "opener", "parent",
                "parseFloat", "parseInt", "postMessage", "self", "top", "unescape", "window",
            ];
            let get_names = object.get("getOwnPropertyNames")?.as_object().ok_or(JsError::ContextDestroyed)?;
            let global = scope.global();
            if let Some(names_arr) = get_names.call(None, &[global.value()])?.as_object() {
                let len = names_arr.get("length")?.to_number()? as u32;
                for i in 0..len {
                    if let Ok(v) = names_arr.get_index(i) {
                        if let Ok(name) = v.to_string() {
                            if SHIELD_KEEP.binary_search(&name.as_str()).is_err() {
                                let _ = global.delete(&name);
                            }
                        }
                    }
                }
            }
        }
        if !shield.adopt_global_proxy(&kept.proxy)? {
            return Err(JsError::ContextDestroyed);
        }
        Ok(())
    }
    /// A made realm's frame state and bindings: the Window's data, the
    /// page's bindings (pyro-webapi), the module fetcher.
    fn setup_realm(
        self: &Rc<Self>,
        realm: &Realm,
        key: FrameKey,
        nav: Rc<PageNav>,
        dom: &Rc<pyro_webapi::PageDom>,
    ) -> Result<(), JsError> {
        realm.set_global_data::<Window>(WindowData::for_frame(
            self.sched.clone(),
            nav,
            dom,
            Rc::downgrade(self),
            key,
        ))?;
        {
            // Engine code only, up to the bindings and init scripts below.
            let _setup = realm.setup_without_watchdog();
            let scope = realm.scope()?;
            let helpers = pyro_webapi::install_with_helpers(&scope, dom.clone())?;
            // Uncaught exceptions of the realm's callbacks fire `error` at the Window.
            realm.set_exception_reporter(Some(pyro_webapi::lifecycle::report_exception));
            if crate::clock::page_clock_enabled() {
                scope.eval(crate::clock::DATE_SCRIPT, Some("pyro://internal/clock.js"), 1)?;
            }
            window::init_frame_indices(&scope, helpers.get_atom("accessor")?)?;
            window::init_location_unforgeables(&scope, helpers)?;
        }
        loader::install_module_fetcher(self.sched.clone(), key, realm);
        Ok(())
    }
    /// Lists the realm among its frame's (before any script of it runs:
    /// `world_of` finds it there).
    fn push_realm(&self, key: FrameKey, world: Option<String>, realm: &Realm) -> Result<(), JsError> {
        let entry = FrameRealm { world, realm: realm.clone() };
        match key.child {
            None => self.root.borrow_mut().realms.push(entry),
            Some(id) => {
                self.children.borrow_mut().get_mut(&id).ok_or(JsError::ContextDestroyed)?.main_frame.realms.push(entry)
            }
        }
        Ok(())
    }
    /// What runs in a listed realm: frame indices, `bindings` (the ones
    /// that apply to the world) and `scripts` (the world's init scripts).
    fn finish_realm(
        self: &Rc<Self>,
        realm: &Realm,
        key: FrameKey,
        world: &Option<String>,
        bindings: &[Binding],
        scripts: &[InitScript],
    ) -> Result<(), JsError> {
        window::refresh_frame_indices(realm, self, key)?;
        for binding in bindings.iter().filter(|b| b.applies_to(world.as_deref())) {
            let scope = realm.scope()?;
            if let Err(e) = scope.install_binding(&binding.name) {
                scope.report_exception(&e);
            }
        }
        for script in scripts.iter().filter(|s| s.world == *world) {
            let scope = realm.scope()?;
            if let Err(e) = scope.eval(&script.source, Some(&format!("init-script:{}", script.id)), 1) {
                scope.report_exception(&e);
            }
        }
        Ok(())
    }
    fn window_class(&self) -> pyro_js::ClassId {
        self.class.get()
    }

    fn refresh_indices(self: &Rc<Self>, key: FrameKey) {
        let realms: smallvec::SmallVec<[Realm; 2]> = self
            .with_frame(key, |f| {
                // A deferred realm defines its indices when it is made.
                f.realms.iter().filter(|w| !w.realm.is_deferred()).map(|w| w.realm.clone()).collect()
            })
            .unwrap_or_default();
        for realm in realms {
            if let Err(e) = window::refresh_frame_indices(&realm, self, key) {
                if let Ok(scope) = realm.scope() {
                    scope.report_exception(&e);
                }
            }
        }
    }
    /// The pending `<object>`/`<embed>` elements (not rendered when connected) that are rendered
    /// now get their child navigable; those no longer connected, or no longer showing a document,
    /// are dropped. HTML runs the element's steps again when its rendering changes.
    pub fn connect_rendered_objects(self: &Rc<Self>, mut before_connect: impl FnMut(FrameKey)) {
        if self.pending_objects.borrow().is_empty() {
            return;
        }
        // Skip redundant layout visibility checks across checkpoints when neither DOM nor
        // style/viewport changed since the last check (single-parent common case).
        let single_parent_stamp = {
            let pending = self.pending_objects.borrow();
            let first_parent = pending[0].0;
            if pending.iter().all(|(p, _, _)| *p == first_parent) {
                self.page_dom(first_parent).and_then(|pd| {
                    let layout = pd.try_layout()?;
                    let dom = pd.dom.try_borrow().ok()?;
                    Some((first_parent, layout.observation_stamp(&dom)))
                })
            } else {
                None
            }
        };
        if let Some(stamp) = single_parent_stamp {
            if self.pending_objects_checked_at.get() == Some(stamp) {
                return;
            }
        }
        let pending = std::mem::take(&mut *self.pending_objects.borrow_mut());
        for (parent, loader, node) in pending {
            let keep = {
                let dom = self.dom.borrow();
                dom.is_connected(node).unwrap_or(false) && dom.is_document_object(node)
            };
            if keep && self.owner(node).is_none() {
                // Puts it back when it is still not rendered.
                before_connect(parent);
                let _ = self.connected(parent, &loader, node);
            }
        }
        let next_stamp = {
            let remaining = self.pending_objects.borrow();
            if remaining.is_empty() {
                None
            } else {
                let first_parent = remaining[0].0;
                if remaining.iter().all(|(p, _, _)| *p == first_parent) {
                    self.page_dom(first_parent).and_then(|pd| {
                        let layout = pd.try_layout()?;
                        let dom = pd.dom.try_borrow().ok()?;
                        Some((first_parent, layout.observation_stamp(&dom)))
                    })
                } else {
                    None
                }
            }
        };
        self.pending_objects_checked_at.set(next_stamp);
    }
    pub fn connected(self: &Rc<Self>, parent: FrameKey, loader: &LoaderId, node: NodeId) -> Result<(), JsError> {
        if !self.matches(parent, loader) {
            return Ok(());
        }
        // When an iframe is adopted into another document (e.g. parentNode.appendChild(grandchild)),
        // the destination document's mutation flush can run Connected before the source document's
        // flush runs Disconnected. Detach the old frame first so the new frame is created cleanly.
        if let Some(old_key) = self.owner(node) {
            if self.parent_key(old_key) == parent {
                return Ok(());
            }
            let documents = self.subtree_documents(old_key);
            let unload = documents.first().is_some_and(|d| pyro_webapi::permissions_policy::unload_allowed(d));
            for (i, document) in documents.iter().enumerate() {
                pyro_webapi::lifecycle::removed(document, i == 0 && unload);
            }
            if !self.matches(parent, loader) {
                return Ok(());
            }
            if self.owner(node) == Some(old_key) {
                self.abort_navigations_of_subtree(old_key);
                if self.owner(node) == Some(old_key) {
                    self.detach(old_key);
                }
            }
            if self.owner(node).is_some() {
                return Ok(());
            }
        }
        let ancestor = self.frame(parent).ok_or(JsError::ContextDestroyed)?;
        let (name, mut sandbox) = {
            let dom = self.dom.borrow();
            if !dom.is_connected(node).unwrap_or(false) || dom.owner_document(node).ok().flatten() != ancestor.document
            {
                return Ok(());
            }
            // An `<object>` or `<embed>` that is not being rendered (`display: none`) represents
            // nothing: no child navigable (HTML "the embed element", "the object element").
            if dom.is_document_object(node) {
                if let Some(page_dom) = ancestor.page_dom.as_ref() {
                    if !page_dom.layout().check_visibility(&dom, node, Default::default()) {
                        let mut pending = self.pending_objects.borrow_mut();
                        if !pending.iter().any(|(_, _, n)| *n == node) {
                            pending.push((parent, loader.clone(), node));
                            self.pending_objects_checked_at.set(None);
                        }
                        return Ok(());
                    }
                }
            }
            let mut sandbox = Sandbox::parse(dom.get_attribute(node, "sandbox").ok().flatten());
            let is_iframe = dom.element(node).is_ok_and(|el| el.is_html() && &*el.name.local == "iframe");
            if is_iframe {
                if let Some(req) = crate::csp_embedded::required_policy(dom.get_attribute(node, "csp").ok().flatten(), None, &ancestor.url) {
                    if let Some(flags) = Sandbox::from_csp(&req) {
                        sandbox.merge(flags);
                    }
                }
            }
            (
                dom.get_attribute(node, "name").ok().flatten().unwrap_or("").to_owned(),
                sandbox,
            )
        };
        let own_opaque = sandbox.opaque;
        sandbox.opaque |= ancestor.sandbox.opaque;
        sandbox.scripts_disabled |= ancestor.sandbox.scripts_disabled;
        sandbox.automatic_features_blocked |= ancestor.sandbox.automatic_features_blocked;
        sandbox.popups_blocked |= ancestor.sandbox.popups_blocked;
        sandbox.document_domain_blocked |= ancestor.sandbox.document_domain_blocked;
        sandbox.forms_blocked |= ancestor.sandbox.forms_blocked;
        sandbox.propagates_to_popups |= ancestor.sandbox.propagates_to_popups;
        sandbox.downloads_blocked |= ancestor.sandbox.downloads_blocked;
        sandbox.storage_access_blocked |= ancestor.sandbox.storage_access_blocked;
        sandbox.presentation_blocked |= ancestor.sandbox.presentation_blocked;
        // Blink's Page::kMaxNumberOfFrames: a page holds at most 1000 subframes.
        if self.children.borrow().len() >= 1000 {
            return Err(JsError::Range("child frame limit reached".into()));
        }
        let mut depth = 0;
        let mut current = Some(parent);
        while let Some(k) = current {
            depth += 1;
            if depth > 32 {
                return Err(JsError::Range("child frame depth limit reached".into()));
            }
            current = self.with_frame(k, |f| f.parent_key).flatten();
        }
        let id = self.next();
        let key = FrameKey { page: self.page, child: Some(id) };
        let fid = FrameId(format!("{id:032X}"));
        debug_assert_eq!(child_of_frame_id(&fid.0), Some(id));
        let lid = LoaderId(format!("{:032X}", self.next()));
        let restore = (!self.with_frame(parent, |f| f.loaded).unwrap_or(false))
            .then(|| self.pop_pending_child_restore(parent))
            .flatten();
        let target_step = self.root_nav.joint_current_step();
        let sync_blank_restore = restore.as_ref().and_then(|snap| {
            let entry = snap
                .entries
                .iter()
                .rposition(|e| e.step <= target_step)
                .map(|i| &snap.entries[i])
                .unwrap_or_else(|| &snap.entries[snap.index.min(snap.entries.len().saturating_sub(1))]);
            crate::matches_about_blank(entry.url()).then(|| entry.clone())
        });
        let origin = if sandbox.opaque { "null".into() } else { ancestor.origin.clone() };
        let opaque_origin = if own_opaque { self.next() } else { ancestor.opaque_origin };
        let (base_url, initial_frame_url) = if let Some(ref entry) = sync_blank_restore {
            let base_url = entry.about_base_url().map(str::to_owned).unwrap_or_else(|| ancestor.base_url.clone());
            (base_url, entry.url().to_owned())
        } else {
            (ancestor.base_url.clone(), "about:blank".into())
        };
        let nav = PageNav::new_child(&self.root_nav, self.page, fid.clone(), self.sched.clone(), self.observer.clone());
        // The container's referrer policy when the initial about:blank document's navigation began.
        nav.snapshot_container_policy(crate::loader::element_referrer_policy(&self.dom.borrow(), node));
        if let Some(ref entry) = sync_blank_restore {
            if let Some(rp) = entry.local_referrer_policy() {
                nav.snapshot_container_policy(Some(rp));
            }
        }
        let frame = Frame {
            id: fid.clone(),
            parent: Some(ancestor.id.clone()),
            parent_key: Some(parent),
            owner: Some(node),
            name,
            names_by_origin: Default::default(),
            url: initial_frame_url.clone(),
            base_url: base_url.clone(),
            loader_id: lid.clone(),
            origin: origin.clone(),
            opaque_origin,
            realms: Vec::new(),
            dom: None,
            document: None,
            page_dom: None,
            network_idle: Default::default(),
            dom_content_loaded: false,
            loaded: false,
            sandbox,
            fullscreen_container: fullscreen_container(&self.dom.borrow(), node, (ancestor.origin != "null").then_some(ancestor.origin.as_str())),
            unreachable: None,
        };
        self.dom.borrow_mut().add_ref(node).map_err(|e| JsError::type_error(format!("{e:?}")))?;
        self.owner_index.borrow_mut().insert(node, id);
        self.direct_children.borrow_mut().entry(parent).or_default().push(id);
        self.note_child_name(&frame.name);
        self.children.borrow_mut().insert(
            id,
            DocumentState {
                main_frame: frame,
                nav: nav.clone(),
                pending_loader: None,
                pending_frame_attributes: 0,
                lazy_navigation: false,
                unblocked_parent_load: false,
                pending_cancel: None,
                pending_script: None,
                pending_planned: None,
                pending_post_dropped: None,
                load: None,
                stylesheets: Default::default(),
                images: Default::default(),
                preloads: Default::default(),
                speculation: Default::default(),
                refresh: Default::default(),
                _owner_pin: Some(loader::ResourceNode { dom: self.dom.clone(), node }),
                required_csp: None,
                committing_required_csp: None,
                committing_csp_sandbox: None,
                committing_opaque_plugin: false,
                committing_sandbox: None,
                csp_sandbox: None,
                enforce_required_csp: None,
                required_document_policy: None,
                committing_required_document_policy: None,
                nav_required_document_policy: None,
                in_order_scripts: Default::default(),
                written_deferred: Default::default(),
                written_closed: false,
            },
        );
        self.refresh_indices(parent);
        self.emit(PageEvent::FrameChildFrameCreated { parent: ancestor.id, frame_id: fid.clone() });
        let result = (|| {
            let dom = bindings::create(self, key, &initial_frame_url, &lid, true)?;
            if let Some(ref entry) = sync_blank_restore {
                dom.set_base_url(&base_url);
                if let Some(csp) = entry.local_csp() {
                    csp.apply(&dom);
                } else if let Some(creator) = &ancestor.page_dom {
                    if !sandbox.opaque && origin == ancestor.origin {
                        pyro_webapi::csp::InheritedCsp::of(creator).apply(&dom);
                    }
                }
                if let Some(creator) = &ancestor.page_dom {
                    if !sandbox.opaque && origin == ancestor.origin {
                        dom.inherit_initial_referrer(creator);
                        let charset = creator.dom.borrow().charset(creator.document());
                        let _ = dom.dom.borrow_mut().set_charset(dom.document(), charset);
                        let coop_coep_isolated = creator.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone
                            && self.coop_value() == crate::loader::CoopValue::SameOriginPlusCoep;
                        let secure = crate::window::frame_chain_secure(self, key, &initial_frame_url);
                        self.apply_document_isolation(
                            key,
                            &dom,
                            creator.document_isolation(),
                            coop_coep_isolated,
                            secure,
                            secure,
                        );
                    }
                }
                dom.set_ready_state(dom.document(), "complete");
                let snap = restore.expect("sync_blank_restore implies restore");
                nav.restore_child_snapshot(snap, target_step, Some((self.dom.clone(), dom.document())), true);
                nav.set_page_dom(&dom);
                self.store_ancestor_origins(key);
                {
                    let mut children = self.children.borrow_mut();
                    let child = children.get_mut(&id).ok_or(JsError::ContextDestroyed)?;
                    child.main_frame.dom = Some(self.dom.clone());
                    child.main_frame.document = Some(dom.document());
                    child.main_frame.page_dom = Some(dom.clone());
                    child.main_frame.dom_content_loaded = true;
                    child.main_frame.loaded = true;
                    child.main_frame.url = initial_frame_url.clone();
                }
                let scripts = self.settings.borrow().scripts.clone();
                let mut worlds = vec![None];
                for script in scripts {
                    if script.world.is_some() && !worlds.contains(&script.world) {
                        worlds.push(script.world);
                    }
                }
                for world in worlds {
                    self.make_realm(key, nav.clone(), world)?;
                }
                self.emit(PageEvent::FrameNavigated {
                    frame_id: fid.clone(),
                    loader_id: lid.clone(),
                    url: initial_frame_url.clone(),
                    reason: NavigationReason::History,
                    cdp_request_id: None,
                    timestamp: self.started.elapsed().as_secs_f64(),
                    unreachable_url: None,
                });
                if !nav.is_initial_blank() {
                    dom.note_blank_requested();
                }
                dom.set_completely_loaded();
                let timestamp = self.started.elapsed().as_secs_f64();
                self.emit(PageEvent::FrameDomContentLoaded { frame_id: fid.clone(), loader_id: lid.clone(), timestamp });
                self.emit(PageEvent::FrameLoaded { frame_id: fid, loader_id: lid.clone(), timestamp });
                nav.notify_timeline("navigation");
                if let Some(parent_dom) = ancestor.page_dom {
                    dom.run_iframe_load(|| pyro_webapi::lifecycle::resource_loaded(&parent_dom, node, true));
                }
                self.sched.post(pyro_runtime::TaskSource::Navigation, move |b| b.watch_network_idle(key, lid));
                return Ok(());
            }
            if let Some(creator) = &ancestor.page_dom {
                dom.inherit_initial_referrer(creator);
                // CSP: the initial about:blank document has its parent's policies (a page that
                // bypasses CSP has none to give).
                pyro_webapi::csp::InheritedCsp::of(creator).apply(&dom);
                let coop_coep_isolated = creator.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone
                    && self.coop_value() == crate::loader::CoopValue::SameOriginPlusCoep;
                let secure = crate::window::frame_chain_secure(self, key, "about:blank");
                self.apply_document_isolation(
                    key,
                    &dom,
                    creator.document_isolation(),
                    coop_coep_isolated,
                    secure,
                    secure,
                );
            }
            // The initial empty Document is already complete, including during
            // the interval before a non-blank src commits.
            dom.set_ready_state(dom.document(), "complete");
            nav.commit_document("about:blank", HistoryHandling::Replace, Some((self.dom.clone(), dom.document())));
            nav.set_page_dom(&dom);
            self.store_ancestor_origins(key);
            {
                let mut children = self.children.borrow_mut();
                let child = children.get_mut(&id).ok_or(JsError::ContextDestroyed)?;
                child.main_frame.dom = Some(self.dom.clone());
                child.main_frame.document = Some(dom.document());
                child.main_frame.page_dom = Some(dom);
            }
            let scripts = self.settings.borrow().scripts.clone();
            let mut worlds = vec![None];
            for script in scripts {
                if script.world.is_some() && !worlds.contains(&script.world) {
                    worlds.push(script.world);
                }
            }
            for world in worlds {
                self.make_realm(key, nav.clone(), world)?;
            }
            self.emit(PageEvent::FrameNavigated {
                frame_id: fid,
                loader_id: lid.clone(),
                url: "about:blank".into(),
                reason: NavigationReason::InitialFrameNavigation,
                cdp_request_id: None,
                timestamp: self.started.elapsed().as_secs_f64(),
                unreachable_url: None,
            });
            if let Some(snap) = restore {
                let target_entry = nav.restore_child_snapshot(snap, target_step, None, false);
                if let Some(mut children) = self.children.try_borrow_mut().ok() {
                    if let Some(child) = children.get_mut(&id) {
                        child.pending_frame_attributes += 1;
                    }
                }
                let lid_clone = lid.clone();
                self.sched.post(pyro_runtime::TaskSource::Navigation, move |b| {
                    if let Some(mut doc) = b.doc_mut(key) {
                        doc.pending_frame_attributes = doc.pending_frame_attributes.saturating_sub(1);
                    }
                    b.restore_child_history_entry(key, &lid_clone, &target_entry);
                    b.maybe_fire_load(parent);
                });
                return Ok(());
            }
            // Chrome: an iframe re-inserted while the document of its previous frame is still
            // dispatching its window `load` (moved from that document's own load listener) gets a
            // frame that stays on its initial about:blank: it does not navigate, fires no `load` and
            // does not hold its parent's load (else a load listener that moves its iframe loops).
            let quiet = {
                let mut quiet = self.quiet_reinserts.borrow_mut();
                quiet.retain(|(_, page)| page.upgrade().is_some_and(|p| p.is_dispatching_load()));
                quiet.iter().position(|(n, _)| *n == node).map(|i| quiet.remove(i)).is_some()
            };
            let initial = self.initial_iframe_load(node, parent);
            if quiet || matches!(initial, InitialIframeLoad::Suppressed) {
                let mut children = self.children.borrow_mut();
                if let Some(child) = children.get_mut(&id) {
                    if let Some(dom) = &child.main_frame.page_dom {
                        dom.set_ready_state(dom.document(), "complete");
                    }
                    child.main_frame.dom_content_loaded = true;
                    child.main_frame.loaded = true;
                }
            } else if let InitialIframeLoad::Blank { url, explicit } = initial {
                // HTML "process the iframe attributes", initial insertion: run
                // the iframe load event steps before returning to the inserter.
                let (document, frame_id) = {
                    let mut children = self.children.borrow_mut();
                    let child = children.get_mut(&id).ok_or(JsError::ContextDestroyed)?;
                    child.main_frame.dom_content_loaded = true;
                    child.main_frame.loaded = true;
                    child.main_frame.url = url.to_string();
                    (child.main_frame.page_dom.clone().ok_or(JsError::ContextDestroyed)?, child.main_frame.id.clone())
                };
                if url.as_str() != "about:blank" { nav.update_initial_blank_url(url.as_str()); }
                if explicit { document.note_blank_requested(); }
                document.set_completely_loaded();
                let timestamp = self.started.elapsed().as_secs_f64();
                self.emit(PageEvent::FrameDomContentLoaded { frame_id: frame_id.clone(), loader_id: lid.clone(), timestamp });
                self.emit(PageEvent::FrameLoaded { frame_id, loader_id: lid.clone(), timestamp });
                nav.notify_timeline("navigation");
                if let Some(parent_dom) = ancestor.page_dom {
                    if explicit || !is_lazy_iframe(&self.dom.borrow(), node) {
                        document.run_iframe_load(|| pyro_webapi::lifecycle::resource_loaded(&parent_dom, node, true));
                    }
                }
                self.sched.post(pyro_runtime::TaskSource::Navigation, move |b| b.watch_network_idle(key, lid));
            } else {
                self.queue_attributes(key, Some(lid));
            }
            Ok(())
        })();
        if result.is_err() {
            self.detach(key);
        }
        result
    }

    /// HTML shared attribute processing, for an iframe's initial insertion.
    fn initial_iframe_load(&self, node: NodeId, parent: FrameKey) -> InitialIframeLoad {
        let dom = self.dom.borrow();
        let Ok(el) = dom.element(node) else { return InitialIframeLoad::Navigate };
        if !el.is_html() || !matches!(&*el.name.local, "iframe" | "frame") || (&*el.name.local == "iframe" && el.attr("srcdoc").is_some()) {
            return InitialIframeLoad::Navigate;
        }
        let src = el.attr("src");
        let url = src.filter(|raw| !raw.is_empty()).and_then(|raw| {
            let base = crate::loader::node_base_url(&dom, node).and_then(|url| url::Url::parse(&url).ok());
            url::Url::options()
                .base_url(base.as_ref())
                .parse(raw)
                .ok()
                .filter(|u| !pyro_net::is_potentially_dangling_markup(raw, u))
        }).unwrap_or_else(|| url::Url::parse("about:blank").expect("static URL"));
        let blank = url.scheme() == "about" && url.cannot_be_a_base() && url.path() == "blank";
        // The ancestor check leaves about:blank alone, as Chrome does (`FrameLoader::IsURLAllowed`):
        // an about:blank iframe in an about:blank document fires its `load` (WPT
        // dom/nodes/Document-base-url-not-live.window.html). Allow one matching ancestor on initial
        // insertion (`A -> B -> B` in WPT) while cutting off deeper self-embedding recursion;
        // re-navigations matching any ancestor stay blocked in `process_iframe_attributes`.
        let mut ancestor = parent;
        let mut matches = 0usize;
        while !blank {
            let address = self.nav(ancestor).map(|nav| nav.url());
            if address.as_ref().is_some_and(|a| a.split('#').next() == url.as_str().split('#').next()) {
                matches += 1;
                if matches >= 2 {
                    return InitialIframeLoad::Suppressed;
                }
            }
            let next = self.parent_key(ancestor);
            if next == ancestor { break; }
            ancestor = next;
        }
        if blank {
            InitialIframeLoad::Blank { url, explicit: src.is_some() }
        } else {
            InitialIframeLoad::Navigate
        }
    }

    /// The documents of frame `key` and its descendants, the frame's first (pre-order).
    pub fn subtree_documents(&self, key: FrameKey) -> Vec<Rc<pyro_webapi::PageDom>> {
        let mut out = Vec::new();
        let mut stack = vec![key];
        while let Some(k) = stack.pop() {
            out.extend(self.page_dom(k));
            let mut children: Vec<FrameKey> = self.child_keys(k).into_iter().collect();
            children.reverse();
            stack.extend(children);
        }
        out
    }
    /// The frame `key` and its descendants are being removed: each aborts the Navigation API's
    /// ongoing navigation now, while its document is still fully active (see `PageNav::navigation_detaching`).
    pub(crate) fn abort_navigations_of_subtree(&self, key: FrameKey) {
        let mut keys = Vec::new();
        let mut stack = vec![key];
        while let Some(k) = stack.pop() {
            keys.push(k);
            stack.extend(self.child_keys(k));
        }
        let parent_url = self
            .frame(key)
            .and_then(|f| f.parent.and_then(|p| self.key(&p)))
            .and_then(|pk| self.frame(pk))
            .map(|f| f.url);
        for k in keys {
            if let Some(nav) = self.nav(k) {
                nav.navigation_detaching(parent_url.as_deref());
            }
        }
    }
    /// The lazy load check let the deferred iframe go: a queued attribute processing navigates it.
    pub(crate) fn approve_lazy_frame(&self, key: FrameKey, loader: LoaderId) {
        self.lazy_frames.borrow_mut().retain(|(k, _)| *k != key);
        self.queue_attributes(key, Some(loader));
        let ordinal = key
            .child
            .and_then(|id| self.children.borrow().get(&id).map(|c| c.nav.attributes_queued.get()))
            .unwrap_or(0);
        self.lazy_approved.borrow_mut().push((key, ordinal));
    }
    pub fn queue_attributes(&self, key: FrameKey, loader: Option<LoaderId>) {
        let Some(id) = key.child else { return };
        let parent = self.parent_key(key);
        let mut children = self.children.borrow_mut();
        let Some(child) = children.get_mut(&id) else { return };
        child.pending_frame_attributes += 1;
        // HTML "beginning navigation" snapshots the container's referrer policy now (its
        // `location.ancestorOrigins` masking), not when the queued navigation runs.
        let owner = child.main_frame.owner;
        let nav = child.nav.clone();
        drop(children);
        let mut queued_sandbox = None;
        if let Some(owner) = owner {
            let dom = self.dom.borrow();
            nav.snapshot_container_policy(crate::loader::element_referrer_policy(&dom, owner));
            queued_sandbox = Some(Sandbox::parse(dom.get_attribute(owner, "sandbox").ok().flatten()));
        }
        // A `document.open()` on the frame's document from now on stops the navigation the
        // attributes start (a javascript: src).
        let stops = nav.stop_count();
        let nav_seq = self.page_dom(key).map(|dom| dom.navigation_started());
        // HTML "process the iframe attributes" navigates with history handling "replace" when
        // the content document is not completely loaded when the attribute changes (a `src` set
        // from its `load` or `pageshow` handler), not when the queued task runs.
        // Only a `src` set by the frame's own document (its `load` or `pageshow` handler) is judged by
        // the state it was set in. Another document's script (a parent, a grandparent) sets it while the
        // frame's `load` may merely not have run yet, in Pyro's task order, where a browser has run it
        // (a message posted from a grandchild's `load` is delivered before the frame's own): that is
        // judged when the queued task runs, as before.
        let own_script = pyro_js::entry_realm()
            .and_then(|realm| realm.scope().ok().and_then(|scope| pyro_webapi::target::page_of(&scope).ok()))
            .zip(self.page_dom(key))
            .is_some_and(|(entry, own)| Rc::ptr_eq(&entry, &own));
        let completely_loaded = !own_script
            || self.frame(key).is_some_and(|f| f.loaded && f.page_dom.as_ref().is_none_or(|dom| dom.is_completely_loaded()));
        let queued_user_activated = self.page_dom(parent).is_some_and(|d| d.window_open_user_gesture())
            || pyro_js::entry_realm()
                .and_then(|realm| realm.scope().ok().and_then(|scope| pyro_webapi::target::page_of(&scope).ok()))
                .is_some_and(|d| d.window_open_user_gesture());
        nav.attributes_queued.set(nav.attributes_queued.get() + 1);
        self.sched.post(pyro_runtime::TaskSource::Navigation, move |b| {
            if let Some(mut doc) = b.doc_mut(key) {
                doc.pending_frame_attributes -= 1;
                doc.nav.attributes_run.set(doc.nav.attributes_run.get() + 1);
            }
            b.process_iframe_attributes(key, loader.as_ref(), stops, nav_seq, completely_loaded, queued_sandbox, queued_user_activated);
            b.maybe_fire_load(parent);
        });
    }
    pub fn detach(self: &Rc<Self>, key: FrameKey) {
        self.detach_inner(key, true);
    }
    fn detach_inner(self: &Rc<Self>, key: FrameKey, refresh_parent: bool) {
        self.invalidate_focus(key, true);
        let Some((frame_id, owner, parent_key)) = self.with_frame(key, |f| (f.id.clone(), f.owner, f.parent_key)) else {
            return;
        };
        let descendants: FrameKeys = self
            .direct_children
            .borrow()
            .get(&key)
            .map(|ids| ids.iter().map(|&id| FrameKey { page: self.page, child: Some(id) }).collect())
            .unwrap_or_default();
        for child in descendants {
            // Parent `key` is itself being detached: skip redundant index refreshes on it.
            self.detach_inner(child, false);
        }
        if let Some(id) = key.child {
            if let Some(owner) = owner {
                if let Ok(mut dom) = self.dom.try_borrow_mut() {
                    dom.set_frame_document(owner, None);
                }
                let mut owners = self.owner_index.borrow_mut();
                if owners.get(&owner) == Some(&id) {
                    owners.remove(&owner);
                }
            }
            if let Some(parent) = parent_key {
                let mut by_parent = self.direct_children.borrow_mut();
                if let Some(list) = by_parent.get_mut(&parent) {
                    if let Some(pos) = list.iter().position(|&c| c == id) {
                        list.remove(pos);
                    }
                    if list.is_empty() {
                        by_parent.remove(&parent);
                    }
                }
            }
            self.direct_children.borrow_mut().remove(&key);
            // The proxies stay valid for whoever holds them (they reach the removed frame's last
            // document or a shield); only the frame's list of them goes.
            pyro_webapi::drop_reserved(&self.settings.borrow().services, &frame_id.0);
            self.window_proxies.borrow_mut().remove(&id);
            *self.last_frame_docs_sync.borrow_mut() = None;
            let removed = self.children.borrow_mut().remove(&id);
            if let Some(state) = removed {
                if !state.main_frame.name.is_empty() {
                    self.invalidate_child_name_cache();
                }
                self.retired.borrow_mut().push(state);
            }
            if refresh_parent {
                if let Some(parent) = parent_key {
                    self.refresh_indices(parent);
                }
            }
        }
    }
    pub(crate) fn snapshot_children(&self, parent: FrameKey) -> Vec<crate::nav::ChildHistorySnapshot> {
        let mut keys = self.child_keys(parent);
        keys.sort_by_key(|k| k.child.unwrap_or(0));
        keys.into_iter()
            .filter_map(|k| {
                let nav = self.nav(k)?;
                let grandchildren = self.snapshot_children(k);
                Some(nav.snapshot_for_container(grandchildren))
            })
            .collect()
    }

    pub(crate) fn set_pending_child_restores(
        &self,
        parent: FrameKey,
        snaps: Vec<crate::nav::ChildHistorySnapshot>,
    ) {
        if snaps.is_empty() {
            self.pending_child_restores.borrow_mut().remove(&parent);
        } else {
            self.pending_child_restores.borrow_mut().insert(parent, snaps.into());
        }
    }

    pub(crate) fn clear_pending_child_restores(&self, parent: FrameKey) {
        self.pending_child_restores.borrow_mut().remove(&parent);
    }

    fn pop_pending_child_restore(&self, parent: FrameKey) -> Option<crate::nav::ChildHistorySnapshot> {
        let mut map = self.pending_child_restores.borrow_mut();
        let queue = map.get_mut(&parent)?;
        let item = queue.pop_front();
        if queue.is_empty() {
            map.remove(&parent);
        }
        item
    }

    pub fn retire_children(self: &Rc<Self>, parent: FrameKey) {
        let keys: FrameKeys = self
            .direct_children
            .borrow()
            .get(&parent)
            .map(|ids| ids.iter().map(|&id| FrameKey { page: self.page, child: Some(id) }).collect())
            .unwrap_or_default();
        if keys.is_empty() {
            return;
        }
        for key in keys {
            self.detach_inner(key, false);
        }
        self.refresh_indices(parent);
    }
    pub fn has_retired(&self) -> bool {
        !self.retired.borrow().is_empty()
    }
    /// Ends the frames removed from this page (`detach`). Their windows linger while script
    /// still holds them, as a navigated child frame's do (`Realm::linger`): a removed iframe's
    /// window answers `parent`/`top` with null instead of throwing.
    pub fn drain_retired(&self) {
        self.drain_retired_with(true);
    }
    /// `drain_retired` for a page going away: the removed frames' realms end at once.
    pub fn drain_retired_disposing(&self) {
        self.drain_retired_with(false);
    }
    fn drain_retired_with(&self, linger: bool) {
        let retired = std::mem::take(&mut *self.retired.borrow_mut());
        for state in retired {
            state.nav.release_realm_hooks();
            let frame = state.main_frame;
            // (The `perf/` entry types' observers are the document's, `TimelineBuffers::watch`.)
            if let Some(dom) = &frame.page_dom {
                dom.timeline().release_watchers();
            }
            // pyro: what its layout loaded or waits for goes with it (`forget_document`).
            self.layout_bodies.forget_document(&crate::document_client(&frame));
            let linger = linger && frame.page_dom.is_some();
            if let Some(dom) = &frame.page_dom {
                if linger {
                    dom.detach();
                } else {
                    dom.dispose();
                }
            }
            let mut lingered = true;
            let lingering_realms: Vec<(Option<String>, pyro_js::WeakRealm)> = frame
                .realms
                .iter()
                .map(|w| (w.world.clone(), w.realm.downgrade()))
                .collect();
            for world in frame.realms {
                if linger {
                    window::release_roots(&world.realm);
                } else {
                    window::cancel_timers(&world.realm);
                }
                if let Some(dom) = &frame.page_dom {
                    if linger {
                        pyro_webapi::lifecycle::realm_detached(dom, world.realm.id());
                    } else {
                        pyro_webapi::lifecycle::realm_disposed(dom, world.realm.id());
                    }
                }
                if !(linger && world.realm.linger()) {
                    lingered = false;
                    world.realm.dispose();
                }
                self.emit(PageEvent::RealmDestroyed { frame_id: frame.id.clone(), realm: world.realm.id() });
            }
            if linger && lingered {
                if let Some(child_id) = child_of_frame_id(&frame.id.0) {
                    self.lingering.borrow_mut().insert(
                        child_id,
                        LingeringWindow {
                            origin: frame.origin.clone(),
                            page_dom: frame.page_dom.as_ref().map(Rc::downgrade).unwrap_or_default(),
                            realms: lingering_realms,
                        },
                    );
                }
            } else if linger && !lingered {
                if let Some(dom) = &frame.page_dom {
                    dom.dispose();
                }
            }
            if let Some(dom) = &frame.page_dom {
                let _ = dom.dom.borrow_mut().set_document_active(dom.document(), false);
            }
            if let Some(net) = self.settings.borrow().net.clone() {
                net.forget_activity(&frame.loader_id.0);
                if let Some(loader) = &state.pending_loader {
                    net.forget_activity(&loader.0);
                }
            }
            if let Some(parent) = frame.parent {
                self.emit(PageEvent::FrameChildFrameDetached { parent, frame_id: frame.id });
            }
        }
    }
}

/// A frame container's policy inputs for `fullscreen` as a navigation began
/// (`Frame::fullscreen_container`): `allowfullscreen`, the `allow` attribute, and the container's
/// declared origin, which the `'src'` allowlist token (the default of `allow`) stands for.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(crate) struct FullscreenContainer {
    pub allowfullscreen: bool,
    /// The legacy `allowpaymentrequest` attribute (`allow="payment *"`).
    pub allowpaymentrequest: bool,
    pub allow: Option<String>,
    /// The container's raw `src` attribute, for `potential-permissions-policy-violation` reports.
    pub src: Option<String>,
    /// A `sandbox` without `allow-same-origin`: the declared origin is opaque, as its document's.
    pub sandboxed: bool,
    /// For a sandboxed container, the origin its `src` (`'src'` in `allow`) names, which its opaque
    /// documents are matched against by the origin they were loaded from.
    pub sandbox_src_origin: Option<String>,
    /// For a sandboxed container with `src` or `srcdoc`, the URL that initial `'src'` delegation applies to
    /// (subsequent navigations inside the sandboxed frame get a distinct opaque origin and do not inherit `'src'`).
    pub sandbox_src_url: Option<String>,
    /// Permissions Policy "declared origin": opaque (`None`) for a `sandbox` without
    /// `allow-same-origin`; the container document's origin with `srcdoc` or without `src`; else the
    /// origin of the `src` URL, resolved against the container document.
    pub declared_origin: Option<String>,
    /// The `credentialless` attribute (HTML "anonymous iframe"): the frame's documents are in the
    /// anonymous partition of the top-level document (`pyro_webapi::credentialless`).
    pub credentialless: bool,
    /// True when the container had a non-empty `src` URL whose origin is opaque (e.g. `data:`).
    pub opaque_src: bool,
}

/// `parent_origin`: the container document's origin as its frame has it (an about:blank or
/// about:srcdoc document's is the origin it inherited, which its URL does not tell), `None` if opaque.
pub(crate) fn fullscreen_container(dom: &pyro_dom::Dom, owner: NodeId, parent_origin: Option<&str>) -> FullscreenContainer {
    let attr = |name: &str| dom.get_attribute(owner, name).ok().flatten().map(str::to_owned);
    let tuple = |url: &url::Url| {
        let origin = url.origin();
        origin.is_tuple().then(|| origin.ascii_serialization())
    };
    let parent_origin = || parent_origin.map(str::to_owned);
    let sandboxed = attr("sandbox").is_some_and(|v| !v.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("allow-same-origin")));
    let mut opaque_src = false;
    let mut src_url = None;
    let declared_origin = if attr("srcdoc").is_some() {
        src_url = Some("about:srcdoc".to_owned());
        parent_origin()
    } else {
        match attr("src").filter(|v| !v.trim().is_empty()) {
            Some(src) => {
                let mut parsed = url::Url::parse(&pyro_webapi::html::resolve_url(dom, owner, &src)).ok();
                let origin = parsed.as_ref().and_then(tuple);
                if parsed.is_some() && origin.is_none() {
                    opaque_src = true;
                }
                src_url = parsed.as_mut().map(|u| {
                    u.set_fragment(None);
                    u.to_string()
                });
                origin
            }
            None => parent_origin(),
        }
    };
    // A sandboxed container's declared origin is opaque; what its `src` names is kept for `'src'`.
    let (declared_origin, sandbox_src_origin, sandbox_src_url) = if sandboxed {
        (None, declared_origin, src_url)
    } else {
        (declared_origin, None, None)
    };
    FullscreenContainer {
        allowfullscreen: attr("allowfullscreen").is_some(),
        allowpaymentrequest: attr("allowpaymentrequest").is_some(),
        allow: attr("allow"),
        src: attr("src"),
        sandboxed,
        sandbox_src_origin,
        sandbox_src_url,
        declared_origin,
        credentialless: attr("credentialless").is_some(),
        opaque_src,
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Sandbox {
    pub opaque: bool,
    /// No script runs: the `sandbox` attribute without `allow-scripts`, or
    /// the page's `Emulation.setScriptExecutionDisabled`.
    pub scripts_disabled: bool,
    /// The sandboxed automatic features flag (meta refresh): the attribute
    /// without `allow-scripts` only. A page with script execution disabled
    /// still follows a refresh, as Chrome does.
    pub automatic_features_blocked: bool,
    pub popups_blocked: bool,
    /// The sandboxed navigation browsing context flag (any `sandbox` attribute): no navigating
    /// an ancestor below the top-level one.
    pub navigation_blocked: bool,
    /// The sandboxed top-level navigation flags: neither `allow-top-navigation` nor
    /// `allow-top-navigation-by-user-activation`.
    pub top_navigation_blocked: bool,
    /// Only `allow-top-navigation-by-user-activation`: the top-level one only with activation.
    pub top_navigation_needs_activation: bool,
    /// The sandboxed `document.domain` browsing context flag (any sandbox, even with
    /// `allow-same-origin`): setting `document.domain` throws.
    pub document_domain_blocked: bool,
    /// The sandboxed forms browsing context flag (no `allow-forms`): no form submission.
    pub forms_blocked: bool,
    /// The sandbox propagates to auxiliary browsing contexts flag (no
    /// `allow-popups-to-escape-sandbox`): popups take these flags.
    pub propagates_to_popups: bool,
    /// The sandboxed downloads browsing context flag (no `allow-downloads`): no download starts.
    pub downloads_blocked: bool,
    /// The sandboxed storage access browsing context flag (no `allow-storage-access-by-user-activation`):
    /// `document.requestStorageAccess()` rejects.
    pub storage_access_blocked: bool,
    /// The sandboxed presentation browsing context flag (no `allow-presentation`): `new PresentationRequest()`
    /// throws SecurityError (Presentation API § 6.2.1 step 2).
    pub presentation_blocked: bool,
}
impl Sandbox {
    pub fn parse(value: Option<&str>) -> Self {
        let Some(value) = value else { return Self::default() };
        let tokens: Vec<_> = value.split_ascii_whitespace().collect();
        let scripts_disabled = !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-scripts"));
        let top = tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-top-navigation"));
        let top_by_activation =
            tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-top-navigation-by-user-activation"));
        Self {
            opaque: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-same-origin")),
            scripts_disabled,
            automatic_features_blocked: scripts_disabled,
            popups_blocked: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-popups")),
            navigation_blocked: true,
            top_navigation_blocked: !top && !top_by_activation,
            top_navigation_needs_activation: !top && top_by_activation,
            document_domain_blocked: true,
            forms_blocked: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-forms")),
            propagates_to_popups: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-popups-to-escape-sandbox")),
            downloads_blocked: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-downloads")),
            storage_access_blocked: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-storage-access-by-user-activation")),
            presentation_blocked: !tokens.iter().any(|t| t.eq_ignore_ascii_case("allow-presentation")),
        }
    }

    /// Merges every sandbox restriction from `other` into `self` (`|=`).
    pub fn merge(&mut self, other: Self) {
        self.opaque |= other.opaque;
        self.scripts_disabled |= other.scripts_disabled;
        self.automatic_features_blocked |= other.automatic_features_blocked;
        self.popups_blocked |= other.popups_blocked;
        self.navigation_blocked |= other.navigation_blocked;
        self.top_navigation_blocked |= other.top_navigation_blocked;
        self.top_navigation_needs_activation |= other.top_navigation_needs_activation;
        self.document_domain_blocked |= other.document_domain_blocked;
        self.forms_blocked |= other.forms_blocked;
        self.propagates_to_popups |= other.propagates_to_popups;
        self.downloads_blocked |= other.downloads_blocked;
        self.storage_access_blocked |= other.storage_access_blocked;
        self.presentation_blocked |= other.presentation_blocked;
    }

    /// The flags as `PopupTicket` sandbox bits (0: nothing sandboxed).
    pub fn to_bits(self) -> u32 {
        [
            self.opaque,
            self.scripts_disabled,
            self.automatic_features_blocked,
            self.popups_blocked,
            self.navigation_blocked,
            self.top_navigation_blocked,
            self.top_navigation_needs_activation,
            self.document_domain_blocked,
            self.forms_blocked,
            self.propagates_to_popups,
            self.downloads_blocked,
            self.storage_access_blocked,
            self.presentation_blocked,
        ]
        .iter()
        .enumerate()
        .fold(0, |bits, (i, &set)| if set { bits | 1 << i } else { bits })
    }
    pub fn from_bits(bits: u32) -> Self {
        let set = |i: u32| bits & (1 << i) != 0;
        Self {
            opaque: set(0),
            scripts_disabled: set(1),
            automatic_features_blocked: set(2),
            popups_blocked: set(3),
            navigation_blocked: set(4),
            top_navigation_blocked: set(5),
            top_navigation_needs_activation: set(6),
            document_domain_blocked: set(7),
            forms_blocked: set(8),
            propagates_to_popups: set(9),
            downloads_blocked: set(10),
            storage_access_blocked: set(11),
            presentation_blocked: set(12),
        }
    }

    /// The flags of a `Content-Security-Policy` `sandbox` directive in `csp` (enforced policies,
    /// comma-separated; directives semicolon-separated), if it has one: those of a `sandbox`
    /// attribute with the directive's tokens (CSP 3 § 6.3.2.1).
    /// Each enforced policy's flags apply: a document with several policies gets their union
    /// (the first `sandbox` directive of a policy counts, as CSP ignores duplicates).
    pub fn from_csp(csp: &str) -> Option<Self> {
        csp.split(',')
            .filter_map(|policy| {
                // CSP3 2.2.1: a directive with a code point outside the grammar is ignored whole (the
                // next `sandbox` of the policy then counts, as Chrome's).
                policy.split(';').filter(|d| pyro_net::csp::is_valid_directive_text(d)).find_map(|directive| {
                    let directive = directive.trim();
                    let (name, value) =
                        directive.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((directive, ""));
                    name.eq_ignore_ascii_case("sandbox").then(|| Self::parse(Some(value)))
                })
            })
            .reduce(|a, b| Self::from_bits(a.to_bits() | b.to_bits()))
    }
}
/// The sandboxing flags of the enforced CSP `sandbox` directives of a policy container (CSP 3
/// § 6.3.2.1; a `<meta>` policy and a report-only one have none).
pub(crate) fn csp_sandbox_of(csp: &pyro_webapi::csp::InheritedCsp) -> Option<Sandbox> {
    csp.policies
        .iter()
        .filter(|p| !p.report_only && !p.meta)
        .filter_map(|p| Sandbox::from_csp(&p.text))
        .reduce(|a, b| Sandbox::from_bits(a.to_bits() | b.to_bits()))
}
impl Browser {
    pub(crate) fn doc(&self, key: FrameKey) -> Option<DocumentRef<'_>> {
        let page = self.page(key.page)?;
        match key.child {
            None => Some(StateRef::Direct(&page.document)),
            Some(id) => Ref::filter_map(page.frames.children.borrow(), |c| c.get(&id)).ok().map(StateRef::Shared),
        }
    }
    pub(crate) fn doc_mut(&mut self, key: FrameKey) -> Option<DocumentMut<'_>> {
        let page = if key.child.is_none() {
            self.page_mut(key.page)?
        } else {
            self.page_mut_untracked(key.page)?
        };
        match key.child {
            None => Some(StateMut::Direct(&mut page.document)),
            Some(id) => {
                RefMut::filter_map(page.frames.children.borrow_mut(), |c| c.get_mut(&id)).ok().map(StateMut::Shared)
            }
        }
    }
}

impl FrameHost {
    pub(crate) fn with_two_frames<R>(&self, a: FrameKey, b: FrameKey, f: impl FnOnce(&Frame, &Frame) -> R) -> Option<R> {
        match (a.child, b.child) {
            (None, None) => {
                let root = self.root.borrow();
                Some(f(&root, &root))
            }
            (None, Some(bid)) => {
                let root = self.root.borrow();
                let children = self.children.borrow();
                children.get(&bid).map(|bd| f(&root, &bd.main_frame))
            }
            (Some(aid), None) => {
                let children = self.children.borrow();
                let root = self.root.borrow();
                children.get(&aid).map(|ad| f(&ad.main_frame, &root))
            }
            (Some(aid), Some(bid)) => {
                let children = self.children.borrow();
                let ad = children.get(&aid)?;
                let bd = children.get(&bid)?;
                Some(f(&ad.main_frame, &bd.main_frame))
            }
        }
    }
    pub(crate) fn same_origin(&self, a: FrameKey, b: FrameKey) -> bool {
        self.with_two_frames(a, b, frames_same_origin).unwrap_or(false)
    }
    pub(crate) fn same_origin_domain(&self, a: FrameKey, b: FrameKey) -> bool {
        self.with_two_frames(a, b, frames_same_origin_domain).unwrap_or(false)
    }

    /// Attached ancestor frame keys sharing `key`'s exact HTML origin (nearest first).
    pub(crate) fn same_origin_ancestor_keys(&self, key: FrameKey) -> Vec<FrameKey> {
        if self.container_removed(key) {
            return Vec::new();
        }
        if self.with_frame(key, |_| ()).is_none() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cur = key;
        for _ in 0..64 {
            let parent = self.parent_key(cur);
            if parent == cur {
                break;
            }
            if !self.container_removed(parent) && self.same_origin(parent, key) {
                out.push(parent);
            }
            cur = parent;
        }
        out
    }
    /// The iframe a navigation `target` from `source` names, if `source` may
    /// navigate it: its own subtree first, then same-origin frames of the page
    /// (a simplified "find a navigable by target name").
    /// HTML "the rules for choosing a navigable" for `_parent` and `_top` (ASCII
    /// case-insensitive) from frame `source`: `Some(Some(target))` when it may navigate that
    /// navigable, `Some(None)` when sandboxing forbids it (HTML "allowed by sandboxing to
    /// navigate"), None for any other name. A top-level frame is its own parent and top.
    pub fn ancestor_target(&self, source: FrameKey, name: &str, user_activation: bool) -> Option<Option<FrameKey>> {
        let top = name.eq_ignore_ascii_case("_top");
        if !top && !name.eq_ignore_ascii_case("_parent") {
            return None;
        }
        let target = if top { FrameKey::from(self.page) } else { self.parent_key(source) };
        if target == source {
            return Some(Some(source));
        }
        let Some(sandbox) = self.with_frame(source, |f| f.sandbox) else { return Some(None) };
        let allowed = if target.child.is_none() {
            !sandbox.top_navigation_blocked && (!sandbox.top_navigation_needs_activation || user_activation)
        } else {
            !sandbox.navigation_blocked
        };
        Some(allowed.then_some(target))
    }
    pub fn named_frame(&self, source: FrameKey, name: &str) -> Option<FrameKey> {
        if ["", "_blank", "_self", "_parent", "_top"].iter().any(|k| name.eq_ignore_ascii_case(k)) {
            return None;
        }
        // HTML "choose a navigable": the current navigable itself when its target name is
        // `name` (WPT scroll-to-fragid-from-link-is-synchronous: `<a target>` naming the
        // window's own name navigates it, a fragment at once).
        if self.with_frame(source, |f| f.name == name) == Some(true) {
            return Some(source);
        }
        let named: Vec<_> = self
            .children
            .borrow()
            .iter()
            .filter(|(_, d)| d.main_frame.name == name)
            .map(|(id, _)| FrameKey { page: self.page, child: Some(*id) })
            .collect();
        let in_subtree = |key: FrameKey| {
            let mut current = key;
            loop {
                if current == source {
                    return true;
                }
                let parent = self.parent_key(current);
                if parent == current {
                    return false;
                }
                current = parent;
            }
        };
        named
            .iter()
            .find(|&&key| in_subtree(key))
            .or_else(|| named.iter().find(|&&key| self.same_origin(source, key)))
            .copied()
            // The page's root frame (the top-level window) by its name, which every frame of
            // the page may target as its ancestor.
            .or_else(|| {
                let root = FrameKey::from(self.page);
                (root != source && self.with_frame(root, |f| f.name == name) == Some(true)).then_some(root)
            })
    }
    /// HTML "ancestor origins list" of the document frame `key` just committed, kept for its
    /// `location.ancestorOrigins`: its parent document's origin, then the parent document's own
    /// list. A container `referrerpolicy` that hides the parent ([`crate::nav::masks_ancestor_origin`],
    /// as snapshotted when the navigation began, else the attribute now) makes it "null", and the
    /// entries of the parent's list right after it that have its origin too. A top-level document's
    /// list is empty.
    pub(crate) fn store_ancestor_origins(&self, key: FrameKey) {
        let Some(nav) = self.nav(key) else { return };
        let Some((parent, owner, frame_origin)) = self.with_frame(key, |f| (f.parent_key, f.owner, f.origin.clone())) else {
            return;
        };
        let Some(parent) = parent else {
            nav.set_ancestor_origins(Vec::new());
            return;
        };
        let Some(embedder) = self.with_frame(parent, |f| f.origin.clone()) else { return };
        let parent_list = self.nav(parent).map(|n| n.ancestor_origins()).unwrap_or_default();
        let policy = match nav.committed_container_policy() {
            Some(snapshot) => snapshot,
            None => owner.and_then(|owner| crate::loader::element_referrer_policy(&self.dom.borrow(), owner)),
        };
        let masked = policy.is_some_and(|p| crate::nav::masks_ancestor_origin(p, &embedder, &frame_origin));
        let mut list = Vec::with_capacity(parent_list.len() + 1);
        if masked {
            // Every contiguous occurrence of the embedder's origin right after it is masked too.
            list.push("null".to_owned());
            let mut prefix = true;
            list.extend(parent_list.into_iter().map(|o| {
                if prefix && o == embedder {
                    "null".to_owned()
                } else {
                    prefix = false;
                    o
                }
            }));
        } else {
            list.push(embedder);
            list.extend(parent_list);
        }
        nav.set_ancestor_origins(list);
    }
    /// Long Tasks: how a task that only frame `culprit` ran script in is attributed in frame
    /// `observer`'s observers: the entry's `name` and the container element of its attribution
    /// (`TaskAttributionTiming`). `culprit` is None when several frames ran script
    /// (`multiple-contexts`). An ancestor culprit has no container; a descendant's is the child
    /// frame element of the observer's own document on the way down, a same-origin frame beside
    /// the observer its own frame element (the observer may see it when that element's document
    /// is same-origin with it); a cross-origin frame that is neither ancestor nor descendant is
    /// `cross-origin-unreachable`.
    pub(crate) fn longtask_view(
        &self,
        observer: FrameKey,
        culprit: Option<FrameKey>,
    ) -> (&'static str, Option<pyro_webapi::perf::longtask::Container>) {
        let Some(culprit) = culprit else { return ("multiple-contexts", None) };
        let same = self.same_origin(observer, culprit);
        // The frames from `culprit` up to the top: is `observer` one of them, and which one is
        // directly below it.
        let mut below = culprit;
        let mut descendant = false;
        loop {
            let parent = self.parent_key(below);
            if parent == below {
                break;
            }
            if parent == observer {
                descendant = true;
                break;
            }
            below = parent;
        }
        let mut ancestor = false;
        let mut up = observer;
        loop {
            let parent = self.parent_key(up);
            if parent == up {
                break;
            }
            if parent == culprit {
                ancestor = true;
                break;
            }
            up = parent;
        }
        let name = match (same, ancestor, descendant) {
            (true, true, _) => "same-origin-ancestor",
            (true, _, true) => "same-origin-descendant",
            (true, _, _) => "same-origin",
            (false, true, _) => "cross-origin-ancestor",
            (false, _, true) => "cross-origin-descendant",
            (false, _, _) => "cross-origin-unreachable",
        };
        if ancestor || name == "cross-origin-unreachable" {
            return (name, None);
        }
        // The element the task is attributed to, in the document that holds it.
        let element = |frame: FrameKey| -> Option<pyro_webapi::perf::longtask::Container> {
            let (owner, parent) = self.with_frame(frame, |f| (f.owner, f.parent.clone()))?;
            let (owner, parent) = (owner?, self.key(&parent?)?);
            let holder = self.page_dom(parent)?;
            let dom = holder.dom.try_borrow().ok()?;
            let kind = dom.tag_name(owner).ok()?.to_ascii_lowercase();
            let attr = |name: &str| dom.get_attribute(owner, name).ok().flatten().unwrap_or("").to_owned();
            let src = attr(if kind == "object" { "data" } else { "src" });
            Some(pyro_webapi::perf::longtask::Container { kind, src, id: attr("id"), name: attr("name") })
        };
        let container = if !same {
            None
        } else if descendant {
            element(below)
        } else if self.parent_key(culprit) == culprit || !self.same_origin(self.parent_key(culprit), observer) {
            None
        } else {
            element(culprit)
        };
        (name, container)
    }

    pub(crate) fn parent_key(&self, key: FrameKey) -> FrameKey {
        self.with_frame(key, |f| f.parent_key).flatten().unwrap_or(key)
    }
    /// HTML "allowed by sandboxing to navigate" for frame `source` navigating frame `target` of
    /// this page, with or without transient activation: a sandbox navigates only its own frame
    /// and its descendants (the sandboxed navigation browsing context flag), and the top-level
    /// one only with `allow-top-navigation`, or with `allow-top-navigation-by-user-activation`
    /// and activation.
    pub(crate) fn allowed_by_sandboxing(&self, source: FrameKey, target: FrameKey, activation: bool) -> bool {
        if source == target {
            return true;
        }
        let Some(sandbox) = self.with_frame(source, |f| f.sandbox) else { return true };
        let top = FrameKey::from(self.page);
        let mut descendant = false;
        let mut current = target;
        loop {
            let parent = self.parent_key(current);
            if parent == current {
                break;
            }
            if parent == source {
                descendant = true;
                break;
            }
            current = parent;
        }
        if target == top {
            return !sandbox.top_navigation_blocked && (!sandbox.top_navigation_needs_activation || activation);
        }
        descendant || !sandbox.navigation_blocked
    }
    pub fn child_keys(&self, key: FrameKey) -> FrameKeys {
        if !self.has_children() {
            return FrameKeys::new();
        }
        self.direct_children
            .borrow()
            .get(&key)
            .map(|ids| ids.iter().map(|&id| FrameKey { page: self.page, child: Some(id) }).collect())
            .unwrap_or_default()
    }

    /// HTML "document-tree child navigables": child frames whose container element
    /// is in the parent's document tree (excluding iframes inside shadow trees).
    /// Returned in container creation/insertion order (HTML `frames[index]` / `window.length`).
    pub fn document_tree_child_keys(&self, key: FrameKey) -> FrameKeys {
        if !self.has_children() {
            return FrameKeys::new();
        }
        let by_parent = self.direct_children.borrow();
        let Some(ids) = by_parent.get(&key) else { return FrameKeys::new() };
        if ids.is_empty() {
            return FrameKeys::new();
        }
        let page_dom = self.page_dom(key);
        let Some(page_dom) = page_dom else {
            return ids.iter().map(|&id| FrameKey { page: self.page, child: Some(id) }).collect();
        };
        let dom = page_dom.dom.borrow();
        let doc = page_dom.document();
        let children = self.children.borrow();
        ids.iter()
            .filter_map(|&id| {
                let owner = children.get(&id).and_then(|d| d.main_frame.owner);
                owner
                    .is_none_or(|el| dom.root_node(el, false).ok() == Some(doc))
                    .then_some(FrameKey { page: self.page, child: Some(id) })
            })
            .collect()
    }

    /// Count of document-tree child navigables of `key` without allocating a `FrameKeys` list.
    pub(crate) fn document_tree_child_count(&self, key: FrameKey) -> usize {
        if !self.has_children() {
            return 0;
        }
        let by_parent = self.direct_children.borrow();
        let Some(ids) = by_parent.get(&key) else { return 0 };
        if ids.is_empty() {
            return 0;
        }
        let Some(page_dom) = self.page_dom(key) else { return ids.len() };
        let dom = page_dom.dom.borrow();
        let doc = page_dom.document();
        let children = self.children.borrow();
        ids.iter()
            .filter(|&&id| {
                let owner = children.get(&id).and_then(|d| d.main_frame.owner);
                owner.is_none_or(|el| dom.root_node(el, false).ok() == Some(doc))
            })
            .count()
    }

    /// Document-tree child frames sorted by their container elements' DOM tree order
    /// (used for HTML "update the rendering" `requestAnimationFrame` dispatch order).
    pub fn ordered_document_tree_child_keys(&self, key: FrameKey) -> FrameKeys {
        if !self.has_children() {
            return FrameKeys::new();
        }
        let by_parent = self.direct_children.borrow();
        let Some(ids) = by_parent.get(&key) else { return FrameKeys::new() };
        if ids.is_empty() {
            return FrameKeys::new();
        }
        let Some(page_dom) = self.page_dom(key) else {
            return ids.iter().map(|&id| FrameKey { page: self.page, child: Some(id) }).collect();
        };
        let dom = page_dom.dom.borrow();
        let doc = page_dom.document();
        let children = self.children.borrow();
        let mut items: smallvec::SmallVec<[(FrameKey, Option<NodeId>); 4]> = ids
            .iter()
            .filter_map(|&id| {
                let owner = children.get(&id).and_then(|d| d.main_frame.owner);
                owner
                    .is_none_or(|el| dom.root_node(el, false).ok() == Some(doc))
                    .then_some((FrameKey { page: self.page, child: Some(id) }, owner))
            })
            .collect();
        drop(children);
        drop(by_parent);
        if items.len() > 1 {
            items.sort_by(|&(_, oa), &(_, ob)| match (oa, ob) {
                (Some(x), Some(y)) if x != y => {
                    if dom.compare_document_position(x, y).is_ok_and(|pos| pos & 4 != 0) {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                }
                _ => std::cmp::Ordering::Equal,
            });
        }
        items.into_iter().map(|(k, _)| k).collect()
    }
    pub fn realm(self: &Rc<Self>, key: FrameKey, world: Option<&str>) -> Result<Realm, JsError> {
        let existing = self
            .with_frame(key, |f| f.realms.iter().find(|r| r.world.as_deref() == world).map(|r| r.realm.clone()))
            .ok_or(JsError::ContextDestroyed)?;
        if let Some(realm) = existing {
            return Ok(realm);
        }
        let nav = match key.child {
            None => self.root_nav.clone(),
            Some(id) => self.children.borrow().get(&id).ok_or(JsError::ContextDestroyed)?.nav.clone(),
        };
        self.make_realm(key, nav, world.map(str::to_owned))
    }
    /// Whether `realm` is one of the frame's present realms: a document the frame has left has no realm of
    /// it listed (its Window is not the frame's any more, and answers nothing of the frame's state).
    pub(crate) fn owns_realm(&self, key: FrameKey, realm: pyro_js::RealmId) -> bool {
        self.with_frame(key, |f| f.realms.iter().any(|r| r.realm.id() == realm)).unwrap_or(false)
    }
    pub(crate) fn world_of(&self, source: FrameKey, realm: pyro_js::RealmId) -> Result<Option<String>, JsError> {
        self.with_frame(source, |f| f.realms.iter().find(|r| r.realm.id() == realm).map(|r| r.world.clone()))
            .flatten()
            .ok_or(JsError::ContextDestroyed)
    }
    /// Realms of `realm`'s world in the frames of this tree other than `source`.
    /// A removed frame's realms count until they are disposed (`drain_retired`):
    /// its script may still run, and the nodes it wrapped keep those wrappers.
    pub fn sibling_realms(&self, source: FrameKey, realm: pyro_js::RealmId) -> Vec<Realm> {
        let retired = self.retired.borrow();
        let world = match self.world_of(source, realm) {
            Ok(world) => world,
            Err(_) => {
                let of_retired =
                    retired.iter().flat_map(|d| d.main_frame.realms.iter()).find(|r| r.realm.id() == realm);
                match of_retired {
                    Some(r) => r.world.clone(),
                    None => return Vec::new(),
                }
            }
        };
        // A deferred realm has run no script: it holds no wrapper, no
        // listener and no event, which is what these lookups are after.
        let of = |frame: &Frame| {
            frame.realms.iter().find(|r| r.world == world && !r.realm.is_deferred()).map(|r| r.realm.clone())
        };
        let mut realms = Vec::new();
        if source.child.is_some() {
            realms.extend(of(&self.root.borrow()));
        }
        for (id, doc) in self.children.borrow().iter() {
            if source.child != Some(*id) {
                realms.extend(of(&doc.main_frame));
            }
        }
        for doc in retired.iter() {
            realms.extend(of(&doc.main_frame).filter(|r| r.id() != realm && !r.is_disposed()));
        }
        drop(retired);
        // The pages sharing the DOM store (opener and popups): all their frames' realms of the world.
        for peer in self.dom_group() {
            realms.extend(of(&peer.root.borrow()));
            for doc in peer.children.borrow().values() {
                realms.extend(of(&doc.main_frame));
            }
            for doc in peer.retired.borrow().iter() {
                realms.extend(of(&doc.main_frame).filter(|r| !r.is_disposed()));
            }
        }
        realms
    }

    /// The other live pages sharing this page's DOM store, through openers and popups.
    pub(crate) fn dom_group(&self) -> Vec<Rc<FrameHost>> {
        if self.dom_peers.borrow().is_empty() {
            return Vec::new();
        }
        let mut out: Vec<Rc<FrameHost>> = Vec::new();
        let mut todo: Vec<Rc<FrameHost>> = self.dom_peers.borrow().iter().filter_map(std::rc::Weak::upgrade).collect();
        while let Some(host) = todo.pop() {
            if host.page == self.page || out.iter().any(|h| h.page == host.page) || !Rc::ptr_eq(&host.dom, &self.dom) {
                continue;
            }
            todo.extend(host.dom_peers.borrow().iter().filter_map(std::rc::Weak::upgrade));
            out.push(host);
        }
        out
    }
    pub fn document_value<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        source: FrameKey,
        target: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        if !self.same_origin_domain(source, target) {
            return Ok(s.null());
        }
        let name = self.world_of(source, s.realm().id())?;
        let realm = self.realm(target, name.as_deref())?;
        let scope = realm.scope()?;
        let doc = scope.global().get("document")?;
        let value = pyro_js::Persistent::new(&scope, doc);
        Ok(value.get(s))
    }
    pub(crate) fn document_value_across<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        source_host: &Rc<Self>,
        source: FrameKey,
        target: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        let same = source_host
            .frame(source)
            .zip(self.frame(target))
            .is_some_and(|(a, b)| frames_same_origin_domain(&a, &b));
        if !same {
            return Ok(s.null());
        }
        let name = source_host.world_of(source, s.realm().id())?;
        let realm = self.realm(target, name.as_deref())?;
        let scope = realm.scope()?;
        let doc = scope.global().get("document")?;
        let value = pyro_js::Persistent::new(&scope, doc);
        Ok(value.get(s))
    }
    pub(crate) fn window_value_for_incumbent<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        source: FrameKey,
        target: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        if source != target {
            let _ = self.world_of(source, s.realm().id())?;
        }
        if let Some((inc_host, inc_key)) = incumbent_window() {
            if Rc::ptr_eq(&inc_host, self) && inc_key != source {
                if let Some(realm) = pyro_js::entry_realm().filter(|r| r.id() != s.realm().id() && !r.is_disposed()) {
                    if let Ok(inc_scope) = realm.scope() {
                        let v = self.window_value(&inc_scope, inc_key, target)?;
                        return Ok(pyro_js::Persistent::new(&inc_scope, v).get(s));
                    }
                }
            }
        }
        self.window_value(s, source, target)
    }
    pub fn window_value<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        source: FrameKey,
        target: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        if source == target {
            return Ok(s.global().value());
        }
        // A realm that is not one of the frame's present realms (its document was left) has no window
        // relations: what it reaches through `parent`, `top` or `frames` would be reached as the document the
        // frame shows now, which can be of another origin.
        let name = self.world_of(source, s.realm().id())?;
        let domain_modified = self.page_dom(source).and_then(|p| p.document_domain()).is_some()
            || self.page_dom(target).and_then(|p| p.document_domain()).is_some();
        if self.same_origin_domain(source, target) {
            if !domain_modified || name.is_some() || self.was_handed(target) {
                let realm = self.realm(target, name.as_deref())?;
                let scope = realm.scope()?;
                let value = pyro_js::Persistent::new(&scope, scope.global().value());
                if name.is_none() {
                    self.note_handed(target);
                }
                return Ok(value.get(s));
            }
            if name.is_none() && Realm::can_adopt_global_proxy() {
                if let (Some(id), Some(key)) = (target.child, self.with_frame(source, proxy_key)) {
                    let existing = self.window_proxies.borrow().get(&id).and_then(|p| {
                        p.entries
                            .iter()
                            .find(|e| e.shielded && e.handed.get() && e.key == key)
                            .map(|e| e.proxy.get(s))
                    });
                    if let Some(proxy_val) = existing {
                        let realm = self.realm(target, None)?;
                        let persistent = pyro_js::Persistent::new(s, proxy_val);
                        if realm.adopt_global_proxy(&persistent).unwrap_or(false) {
                            if let Some(p) = self.window_proxies.borrow_mut().get_mut(&id) {
                                if let Some(e) = p.entries.iter_mut().find(|e| e.shielded && e.handed.get() && e.key == key) {
                                    e.shielded = false;
                                }
                            }
                            return Ok(proxy_val);
                        }
                    }
                }
            }
        }
        // The accessor's own origin has a proxy of this frame that now shields the frame's current
        // document: that proxy is what it holds as the frame's window (one object across the frame's
        // navigations, as `iframe.contentWindow` is in a browser). Only the main world has it: the proxies
        // are the page's, and an isolated world's script has a window of its own.
        if name.is_none() {
            if let Some(key) = self.with_frame(source, proxy_key) {
                if let Some(proxy) = self.shielded_proxy(s, &key, target) {
                    return Ok(proxy);
                }
            }
            if domain_modified && self.was_handed(target) && self.same_origin(source, target) {
                if let Ok(realm) = self.realm(target, None) {
                    if let Ok(scope) = realm.scope() {
                        let value = pyro_js::Persistent::new(&scope, scope.global().value());
                        return Ok(value.get(s));
                    }
                }
            }
        }
        let data = CrossWindowData {
            host: Rc::downgrade(self),
            source: Some(source),
            from: None,
            target,
            foreign: false,
            dynamic: true,
            require_domain_modified: target.child.is_some() && !domain_modified,
            holder: None,
        };
        cross_window(s, data, pyro_js::IdentityKey(0x4652414d45505258, target.child.unwrap_or(0)))
    }
    /// The proxy of child frame `target` for the origin of `source`'s document, when it was handed to scripts
    /// of that origin (the frame was of that origin once) and now shields the frame's current document.
    fn shielded_proxy<'s>(&self, s: &pyro_js::Scope<'s>, key: &str, target: FrameKey) -> Option<pyro_js::Value<'s>> {
        let id = target.child?;
        let proxies = self.window_proxies.borrow();
        let kept = proxies.get(&id)?.entries.iter().find(|e| e.shielded && e.handed.get() && e.key == key)?;
        Some(kept.proxy.get(s))
    }
    fn was_handed(&self, target: FrameKey) -> bool {
        let Some(id) = target.child else { return false };
        self.window_proxies
            .borrow()
            .get(&id)
            .and_then(|p| p.entries.iter().find(|e| !e.shielded))
            .is_some_and(|kept| kept.handed.get())
    }
    /// Notes that the proxy of child frame `target` that reaches its document now (the one that is not
    /// shielded) was handed to a script other than the document's own: `window_value` and its likes hand
    /// out that proxy to a same-origin accessor.
    fn note_handed(&self, target: FrameKey) {
        let Some(id) = target.child else { return };
        if let Some(kept) = self.window_proxies.borrow().get(&id).and_then(|p| p.entries.iter().find(|e| !e.shielded)) {
            if !kept.handed.get() {
                kept.handed.set(true);
            }
        }
    }
    /// `window.opener` of frame `key`: the window of the opener page's frame that opened it (its
    /// top-level window unless `window.open` ran in a child frame) for the top-level frame of a
    /// popup that kept its opener (null for
    /// child frames, other pages, and a closed opener). Same-origin openers
    /// are reached directly; otherwise a cross-origin stand-in.
    pub fn opener_window<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        key: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        if self.frame(key).is_none() || self.container_removed(key) {
            return Ok(s.null());
        }
        if let Some(child) = key.child {
            let opener = self.child_openers.borrow().get(&child).copied();
            return match opener {
                Some(opener_key) => self.window_value(s, key, opener_key),
                None => Ok(s.null()),
            };
        }
        self.opener_window_as(s, key)
    }

    pub(crate) fn set_child_opener(&self, child: u64, opener: FrameKey) {
        self.child_openers.borrow_mut().insert(child, opener);
    }

    pub(crate) fn clear_opener(&self, key: FrameKey) {
        if let Some(child) = key.child {
            self.child_openers.borrow_mut().remove(&child);
        } else {
            *self.opener.borrow_mut() = None;
            if let Some(ticket) = self.popup.borrow().as_ref() {
                ticket.clear_opener();
            }
        }
    }

    /// `window.opener` of this page's top-level window, as the window `mine` of this page (the realm
    /// `s` runs in) reads it: `opener` is one of the properties a cross-origin window shows (a frame
    /// of the popup reads its parent's).
    pub(crate) fn opener_window_as<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        mine: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        // A popup whose opener set `popup.opener = null` before it existed.
        if self.popup.borrow().as_ref().is_some_and(|t| t.opener_cleared()) {
            return Ok(s.null());
        }
        let Some(opener) = self.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade) else { return Ok(s.null()) };
        let target = self
            .opener_frame
            .get()
            .filter(|k| k.page == opener.page && opener.frame(*k).is_some())
            .unwrap_or_else(|| FrameKey::from(opener.page));
        let (Some(mine_frame), Some(theirs)) = (self.frame(mine), opener.frame(target)) else { return Ok(s.null()) };
        let same_origin = frames_same_origin_domain(&mine_frame, &theirs);
        let world = self.world_of(mine, s.realm().id())?;
        if same_origin {
            let realm = opener.realm(target, world.as_deref())?;
            let scope = realm.scope()?;
            let value = pyro_js::Persistent::new(&scope, scope.global().value());
            if world.is_none() {
                opener.note_handed(target);
            }
            return Ok(value.get(s));
        }
        if world.is_none() {
            if let Some(proxy) = opener.shielded_proxy(s, &proxy_key(&mine_frame), target) {
                return Ok(proxy);
            }
        }
        opener_proxy(s, &opener, target, Some((Rc::downgrade(self), mine)))
    }
    pub fn relation<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        key: FrameKey,
        top: bool,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        // HTML `parent`/`top`: null once the window's navigable is gone (its container, or an
        // ancestor's, was removed: `detach` dropped the frame and its descendants).
        if self.with_frame(key, |_| ()).is_none()
            || (self.container_removed(key) && !self.page_dom(key).is_some_and(|d| d.in_unload()))
        {
            return Ok(s.null());
        }
        self.window_value_for_incumbent(s, key, if top { self.page.into() } else { self.parent_key(key) })
    }
    /// Whether the container element of frame `key`, or of one of its ancestors, is no longer
    /// connected: the navigable is being removed (its `load` handler removed the iframe before the
    /// removal's post-flush `detach` ran), so its window has no parent, top or browsing context.
    pub(crate) fn container_removed(&self, key: FrameKey) -> bool {
        let mut key = key;
        loop {
            let Some((owner, parent)) = self.with_frame(key, |f| (f.owner, f.parent_key)) else { return true };
            let (Some(owner), Some(parent)) = (owner, parent) else { return false };
            let Some(dom) = self.page_dom(parent) else { return false };
            let still_in_parent = dom.dom.try_borrow().ok().and_then(|d| {
                Some(d.is_connected(owner).ok()? && d.owner_document(owner).ok().flatten() == Some(dom.document()))
            });
            if still_in_parent == Some(false) {
                return true;
            }
            key = parent;
        }
    }
    pub fn frame_element<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        key: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        let parent = self.parent_key(key);
        if parent == key || !self.same_origin_domain(key, parent) {
            return Ok(s.null());
        }
        let owner = self.with_frame(key, |f| f.owner).flatten().ok_or(JsError::ContextDestroyed)?;
        let dom = self.page_dom(parent).ok_or(JsError::ContextDestroyed)?;
        let world = self.world_of(key, s.realm().id())?;
        let realm = self.realm(parent, world.as_deref())?;
        let scope = realm.scope()?;
        let node = pyro_webapi::node::wrap_node(&scope, &dom, owner)?;
        Ok(pyro_js::Persistent::new(&scope, node.value()).get(s))
    }
}

/// The cross-origin stand-in for `opener`'s top-level window (one per
/// realm), as frame `from` (the popup's top-level frame) sees it.
/// Whether frames `a` and `b` (of any pages) are same origin.
pub(crate) fn frames_same_origin(a: &Frame, b: &Frame) -> bool {
    if a.origin == "null" || b.origin == "null" {
        a.origin == b.origin && a.opaque_origin == b.opaque_origin
    } else {
        a.origin == b.origin
    }
}

/// HTML "same origin-domain" check: if either document has set `document.domain`,
/// both must have set it to the same value and share the same scheme; otherwise
/// falls back to `frames_same_origin`.
pub(crate) fn frames_same_origin_domain(a: &Frame, b: &Frame) -> bool {
    let iso_a = isolation_of(a) != 0;
    let iso_b = isolation_of(b) != 0;
    if iso_a != iso_b {
        return false;
    }
    if a.page_dom.as_ref().is_some_and(|p| p.origin_keyed())
        || b.page_dom.as_ref().is_some_and(|p| p.origin_keyed())
    {
        return frames_same_origin(a, b);
    }
    let da = a.page_dom.as_ref().and_then(|p| p.document_domain());
    let db = b.page_dom.as_ref().and_then(|p| p.document_domain());
    match (da, db) {
        (Some(da), Some(db)) => {
            let sa = a.origin.split_once("://").map(|(s, _)| s);
            let sb = b.origin.split_once("://").map(|(s, _)| s);
            sa.is_some() && sa == sb && da == db
        }
        (None, None) => frames_same_origin(a, b),
        _ => false,
    }
}

impl FrameHost {
    /// Resolves a removed or lingering child frame's realm when `source` is same-origin-domain with
    /// it, so held WindowProxies of discarded nested frames keep pointing at their lingering `Window`.
    pub(crate) fn lingering_window_realm(
        &self,
        source: FrameKey,
        target: FrameKey,
        require_domain: bool,
        world: Option<&str>,
    ) -> Option<Realm> {
        let child_id = target.child?;
        let src_frame = self.frame(source);
        let (src_origin, src_dom) = match &src_frame {
            Some(f) => (f.origin.clone(), f.page_dom.clone()),
            None => {
                let sc = source.child?;
                let retired = self.retired.borrow();
                if let Some(d) = retired.iter().find(|d| child_of_frame_id(&d.main_frame.id.0) == Some(sc)) {
                    (d.main_frame.origin.clone(), d.main_frame.page_dom.clone())
                } else {
                    drop(retired);
                    let lingering = self.lingering.borrow();
                    let l = lingering.get(&sc)?;
                    (l.origin.clone(), l.page_dom.upgrade())
                }
            }
        };
        let same_origin_domain_with = |origin: &str, dom: Option<&Rc<pyro_webapi::PageDom>>| -> bool {
            let src_domain = src_dom.as_ref().and_then(|p| p.document_domain());
            let tgt_domain = dom.and_then(|p| p.document_domain());
            if require_domain && src_origin != origin && !(src_domain.is_some() && tgt_domain.is_some()) {
                return false;
            }
            if src_dom.as_ref().is_some_and(|p| p.origin_keyed()) || dom.is_some_and(|p| p.origin_keyed()) {
                return src_origin == origin && origin != "null";
            }
            match (src_domain, tgt_domain) {
                (Some(da), Some(db)) => {
                    let sa = src_origin.split_once("://").map(|(s, _)| s);
                    let sb = origin.split_once("://").map(|(s, _)| s);
                    sa.is_some() && sa == sb && da == db
                }
                (None, None) => src_origin == origin && origin != "null",
                _ => false,
            }
        };
        if let Some(child) = self.children.borrow().get(&child_id) {
            let f = &child.main_frame;
            if same_origin_domain_with(&f.origin, f.page_dom.as_ref()) {
                if let Some(r) = f.realms.iter().find(|r| r.world.as_deref() == world) {
                    return Some(r.realm.clone());
                }
            }
        }
        if let Some(d) = self.retired.borrow().iter().find(|d| child_of_frame_id(&d.main_frame.id.0) == Some(child_id)) {
            let f = &d.main_frame;
            if same_origin_domain_with(&f.origin, f.page_dom.as_ref()) {
                if let Some(r) = f.realms.iter().find(|r| r.world.as_deref() == world) {
                    return Some(r.realm.clone());
                }
            }
        }
        if let Some(l) = self.lingering.borrow().get(&child_id) {
            let dom = l.page_dom.upgrade();
            if same_origin_domain_with(&l.origin, dom.as_ref()) {
                if let Some((_, weak)) = l.realms.iter().find(|(w, _)| w.as_deref() == world) {
                    return weak.upgrade();
                }
            }
        }
        None
    }

    /// Frame `target` of this page as window `accessor` of another page (a
    /// popup's opener) sees it: its global when the two are same origin,
    /// else a cross-origin window (`CrossWindowData::foreign`), one object
    /// per frame and accessing realm.
    pub(crate) fn foreign_window<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        target: FrameKey,
        accessor: (&Rc<FrameHost>, FrameKey),
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        let (Some(theirs), Some(mine)) = (self.frame(target), accessor.0.frame(accessor.1)) else {
            return Err(JsError::ContextDestroyed);
        };
        // The accessor's realm must be one of its frame's present realms, and a world's script has its own window.
        let world = accessor.0.world_of(accessor.1, s.realm().id())?;
        if frames_same_origin_domain(&theirs, &mine) {
            let realm = self.realm(target, world.as_deref())?;
            let scope = realm.scope()?;
            let value = pyro_js::Persistent::new(&scope, scope.global().value());
            if world.is_none() {
                self.note_handed(target);
            }
            return Ok(value.get(s));
        }
        if world.is_none() {
            if let Some(proxy) = self.shielded_proxy(s, &proxy_key(&mine), target) {
                return Ok(proxy);
            }
        }
        let key = pyro_js::IdentityKey(
            0x464f_5245_4947_4e00 ^ u64::from(self.page.0),
            target.child.unwrap_or(u64::MAX),
        );
        let data = CrossWindowData {
            host: Rc::downgrade(self),
            source: None,
            from: Some((Rc::downgrade(accessor.0), accessor.1)),
            target,
            foreign: true,
            dynamic: false,
            require_domain_modified: false,
            holder: None,
        };
        cross_window(s, data, key)
    }

    /// The child window of frame `parent` with index `key` (`"0"`) or with
    /// the target name `key`, as `foreign_window` gives it; `None` for none.
    /// The child window of `parent` whose target name is `name`, if there is one.
    fn named_child(&self, parent: FrameKey, name: &str) -> Option<FrameKey> {
        self.document_tree_child_keys(parent)
            .into_iter()
            .find(|&c| self.with_frame(c, |f| f.name == name) == Some(true))
    }

    pub(crate) fn foreign_child<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        parent: FrameKey,
        key: &str,
        accessor: (&Rc<FrameHost>, FrameKey),
    ) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        let children = self.document_tree_child_keys(parent);
        let index = key.parse::<u32>().ok().filter(|i| i.to_string() == key);
        let child = match index {
            Some(i) => children.get(i as usize).copied(),
            None if key.is_empty() => None,
            None => children.iter().copied().find(|&c| self.with_frame(c, |f| f.name == key) == Some(true)),
        };
        child.map(|child| self.foreign_window(s, child, accessor)).transpose()
    }

    /// The `parent` or `top` of a `foreign` window, as its accessor sees it:
    /// the popup's WindowProxy for the popup's top-level frame.
    fn foreign_ancestor<'s>(
        self: &Rc<Self>,
        s: &pyro_js::Scope<'s>,
        w: &CrossWindowData,
        target: FrameKey,
    ) -> pyro_js::JsResult<pyro_js::Value<'s>> {
        let Some((from, key)) = w.from.as_ref().and_then(|(h, k)| Some((h.upgrade()?, *k))) else {
            return Err(JsError::ContextDestroyed);
        };
        if target != FrameKey::from(self.page) {
            return self.foreign_window(s, target, (&from, key));
        }
        let opener = from.page_dom(key);
        let popup = self.page_dom(target);
        match (opener, popup) {
            (Some(opener), Some(popup)) => {
                Ok(pyro_webapi::popup_window_proxy(s, &opener, &popup)?.unwrap_or_else(|| s.null()))
            }
            _ => Ok(s.null()),
        }
    }
}

fn opener_proxy<'s>(
    s: &pyro_js::Scope<'s>,
    opener: &Rc<FrameHost>,
    target: FrameKey,
    from: Option<(std::rc::Weak<FrameHost>, FrameKey)>,
) -> pyro_js::JsResult<pyro_js::Value<'s>> {
    // One stand-in per window of the opener page (its top-level one, or a child frame's).
    let key = match target.child {
        None => pyro_js::IdentityKey(0x4f50454e45525758, u64::from(opener.page.0)),
        Some(child) => pyro_js::IdentityKey(0x4f50454e45524658, child),
    };
    let data = CrossWindowData { host: Rc::downgrade(opener), source: None, from, target, foreign: false, dynamic: false, require_domain_modified: false, holder: None };
    cross_window(s, data, key)
}

pub(crate) fn cross_origin_proxy_delegate<'s>(
    s: &pyro_js::Scope<'s>,
    proxy: pyro_js::Object<'s>,
    target_realm: &pyro_js::Realm,
) -> Option<pyro_js::Object<'s>> {
    if s.realm().is_shield() {
        return None;
    }
    let caller_win = s.global_data::<crate::Window>()?;
    let caller_host = caller_win.frame_host()?;
    let caller_key = caller_win.frame_key()?;
    let target_scope = target_realm.scope().ok()?;
    let (target_host, target_key) = if let Some(Some(shield_data)) = target_scope.global_data::<WindowShield>() {
        let th = shield_data.host.upgrade()?;
        let tk = shield_data.target;
        if caller_host.same_origin_domain(caller_key, tk) {
            return th.realm(tk, None).ok().and_then(|r| r.global_target_object(s));
        }
        (th, tk)
    } else if let Some(target_win) = target_scope.global_data::<crate::Window>() {
        let th = target_win.frame_host()?;
        let tk = target_win.frame_key()?;
        if caller_host.same_origin_domain(caller_key, tk) {
            return None;
        }
        (th, tk)
    } else {
        return None;
    };
    const CACHE_KEY: &str = "cross origin delegates";
    let cache = match s.kept_value(CACHE_KEY).and_then(|v| v.as_object()) {
        Some(wm) => wm,
        None => {
            let wm_ctor = s.global().get("WeakMap").ok()?.as_object()?;
            let wm = wm_ctor.construct(&[]).ok()?;
            s.keep_value(CACHE_KEY, wm.value());
            wm
        }
    };
    let get_fn = cache.get("get").ok()?.as_object()?;
    if let Some(existing) = get_fn.call(Some(cache), &[proxy.value()]).ok().and_then(|v| v.as_object()) {
        return Some(existing);
    }
    let data = CrossWindowData {
        host: Rc::downgrade(&target_host),
        source: Some(caller_key),
        from: Some((Rc::downgrade(&caller_host), caller_key)),
        target: target_key,
        foreign: false,
        dynamic: false,
        require_domain_modified: false,
        holder: None,
    };
    let stand_in = s.wrap::<CrossWindow>(data, None).ok()?;
    let delegate = s.cross_origin_window_for(stand_in, proxy).ok()?;
    if let Ok(Some(set_fn)) = cache.get("set").map(|v| v.as_object()) {
        let _ = set_fn.call(Some(cache), &[proxy.value(), delegate.value()]);
    }
    Some(delegate)
}

/// The WindowProxy this realm sees for a cross-origin window: HTML's cross-origin object
/// (`Scope::cross_origin_window`) over a `CrossWindow` stand-in, one per identity `key` while
/// either lives (the stand-in keeps the proxy, the proxy's handler the stand-in).
fn cross_window<'s>(
    s: &pyro_js::Scope<'s>,
    data: CrossWindowData,
    key: pyro_js::IdentityKey,
) -> pyro_js::JsResult<pyro_js::Value<'s>> {
    const PROXY: &str = "crossOriginWindowProxy";
    if let Some(stand_in) = s.lookup_identity(key) {
        if let Some(proxy) = s.get_hidden(stand_in, PROXY)?.filter(|p| p.is_object()) {
            return Ok(proxy);
        }
    }
    let dynamic_source = data.source.filter(|_| data.dynamic);
    let dynamic_host = data.host.clone();
    let dynamic_target = data.target;
    let require_domain = data.require_domain_modified;
    let stand_in = s.wrap::<CrossWindow>(data, Some(key))?;
    let proxy = if let Some(source) = dynamic_source {
        let th = dynamic_host.clone();
        let target_fn = s.function("", move |s, _, _| {
            let Some(host) = th.upgrade() else { return Ok(s.null()) };
            if host.frame(dynamic_target).is_none() || host.container_removed(dynamic_target) {
                let world = host.world_of(source, s.realm().id()).ok().flatten();
                if let Some(realm) = host.lingering_window_realm(source, dynamic_target, require_domain, world.as_deref()) {
                    if let Ok(ts) = realm.scope() {
                        return Ok(s.rehome(ts.global().value()));
                    }
                }
                return Ok(s.null());
            }
            let relaxed_ready = !require_domain
                || host.same_origin(source, dynamic_target)
                || (host.page_dom(source).and_then(|p| p.document_domain()).is_some()
                    && host.page_dom(dynamic_target).and_then(|p| p.document_domain()).is_some());
            if relaxed_ready && host.same_origin_domain(source, dynamic_target) {
                let world = host.world_of(source, s.realm().id()).ok().flatten();
                if let Ok(realm) = host.realm(dynamic_target, world.as_deref()) {
                    if let Ok(ts) = realm.scope() {
                        return Ok(s.rehome(ts.global().value()));
                    }
                }
            }
            let origin = host.with_frame(dynamic_target, frame_origin_key).unwrap_or_else(|| "null".into());
            Ok(s.string(&origin))
        })?;
        let ch = dynamic_host;
        let child_fn = s.function("", move |s, _, a| {
            let Some(host) = ch.upgrade() else { return Ok(s.undefined()) };
            let name = a.get(0).to_string()?;
            let child = if let Ok(index) = name.parse::<usize>() {
                host.document_tree_child_keys(dynamic_target).get(index).copied()
            } else {
                host.named_child(dynamic_target, &name)
                    .filter(|&c| host.same_origin_domain(dynamic_target, c))
            };
            match child {
                Some(key) => host.window_value(s, source, key),
                None => Ok(s.undefined()),
            }
        })?;
        let deny_fn = s.function("", |_s, _, a| {
            let name = a.get(0).to_string().unwrap_or_default();
            Err(JsError::dom(
                "SecurityError",
                format!("Blocked a frame from accessing property \"{name}\" of a cross-origin window."),
            ))
        })?;
        s.window_proxy(stand_in, target_fn, child_fn, deny_fn)?
    } else {
        s.cross_origin_window(stand_in)?
    };
    s.set_hidden(stand_in, PROXY, proxy.value())?;
    Ok(proxy.value())
}

/// Strips a trailing `:line:col` suffix from a JSC stack frame location (`url:line:col` -> `url`).
fn strip_stack_line_col(loc: &str) -> &str {
    let Some((before_col, col)) = loc.rsplit_once(':') else { return loc };
    if col.is_empty() || !col.bytes().all(|b| b.is_ascii_digit()) {
        return loc;
    }
    let Some((before_line, line)) = before_col.rsplit_once(':') else { return loc };
    if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
        return loc;
    }
    before_line
}

/// Returns the top-most JavaScript stack frame URL (without `:line:col`), skipping leading
/// `[native code]` and internal (`lightpanda://`, `pyro://`) frames. Returns `None` if the
/// top-most user JS frame has no URL (`eval code@`).
fn top_js_stack_url(stack: &str) -> Option<&str> {
    for line in stack.lines() {
        let rest = line.split_once('@').map_or(line, |(_, r)| r);
        if rest == "[native code]" {
            continue;
        }
        let url = strip_stack_line_col(rest);
        if url.starts_with("lightpanda://") || url.starts_with("pyro://") {
            continue;
        }
        if url.is_empty() {
            return None;
        }
        return Some(url);
    }
    None
}

/// Returns the bottom-most JavaScript stack frame URL (without `:line:col`), skipping trailing
/// `[native code]` frames. Returns `None` if the bottom-most JS frame has no URL (`eval code@`)
/// or belongs to `pyro://`.
fn bottom_js_stack_url(stack: &str) -> Option<&str> {
    for line in stack.lines().rev() {
        let rest = line.split_once('@').map_or(line, |(_, r)| r);
        if rest == "[native code]" {
            continue;
        }
        let url = strip_stack_line_col(rest);
        if url.is_empty() || url.starts_with("pyro://") {
            return None;
        }
        return Some(url);
    }
    None
}

/// Resolves the incumbent window for `window.postMessage` on `host`. When JSC drains microtasks at
/// the end of a child frame's callback (before `EntryGuard` drops), `entry_realm()` still names
/// that finished child frame even though a Promise/async continuation of another frame is running;
/// if `entry`'s document never executed the bottom-most JS stack frame URL and a unique frame on
/// `host` did, use that frame instead.
pub(crate) fn incumbent_window_for(s: &pyro_js::Scope<'_>, host: &Rc<FrameHost>) -> Option<(Rc<FrameHost>, FrameKey)> {
    let (entry_host, entry_key) = incumbent_window()?;
    if host.children.borrow().is_empty() && Rc::ptr_eq(&entry_host, host) {
        return Some((entry_host, entry_key));
    }
    let stack = s.current_stack().ok()?;
    let match_unique = |url: &str| -> Option<FrameKey> {
        let mut keys: Vec<FrameKey> = vec![FrameKey::from(host.page)];
        keys.extend(host.children.borrow().keys().map(|id| FrameKey { page: host.page, child: Some(*id) }));
        let mut matched: Option<FrameKey> = None;
        for key in keys {
            if host.page_dom(key).is_some_and(|dom| dom.matches_script_url_base(url)) {
                if matched.is_some() {
                    return None;
                }
                matched = Some(key);
            }
        }
        matched
    };
    if let Some(top_url) = top_js_stack_url(&stack) {
        if entry_host.page_dom(entry_key).is_some_and(|dom| dom.matches_script_url_base(top_url)) {
            return Some((entry_host, entry_key));
        }
        if let Some(key) = match_unique(top_url) {
            return Some((host.clone(), key));
        }
    }
    let Some(bottom_url) = bottom_js_stack_url(&stack) else {
        return Some((entry_host, entry_key));
    };
    if entry_host.page_dom(entry_key).is_some_and(|dom| dom.matches_script_url_base(bottom_url)) {
        return Some((entry_host, entry_key));
    }
    match_unique(bottom_url).map(|k| (host.clone(), k)).or(Some((entry_host, entry_key)))
}

/// The window whose script is running (HTML's incumbent global, as
/// [`pyro_js::entry_realm`] approximates it): its frame host and key.
pub(crate) fn incumbent_window() -> Option<(Rc<FrameHost>, FrameKey)> {
    let realm = pyro_js::entry_realm()?;
    let scope = realm.scope().ok()?;
    let window = scope.global_data::<Window>()?;
    Some((window.frame_host()?, window.frame_key()?))
}

/// `event.source` of a message from window `source` to window `target`,
/// resolved in the realm reading it: the source's WindowProxy as the target
/// sees it (its global, a cross-origin stand-in, the popup's `opener`, or
/// the opener's `window.open` result). Null for a pair this cannot name (a
/// frame inside a popup or its opener), or once either side is gone.
fn message_source(
    target_host: &Rc<FrameHost>,
    target: FrameKey,
    source_host: &Rc<FrameHost>,
    source: FrameKey,
) -> pyro_webapi::event::MessageSource {
    let (th, sh) = (Rc::downgrade(target_host), Rc::downgrade(source_host));
    Rc::new(move |s| {
        let (Some(th), Some(sh)) = (th.upgrade(), sh.upgrade()) else { return Ok(s.null()) };
        let opener_of = |h: &FrameHost| h.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade);
        let value = if Rc::ptr_eq(&th, &sh) {
            th.window_value(s, target, source)
        } else if source.child.is_none() && opener_of(&th).is_some_and(|o| Rc::ptr_eq(&o, &sh)) {
            th.opener_window_as(s, target)
        } else if opener_of(&sh).is_some_and(|o| Rc::ptr_eq(&o, &th)) {
            if target.child.is_none() && source.child.is_none() {
                let ticket = sh.popup.borrow().clone();
                match (ticket, th.page_dom(target)) {
                    (Some(ticket), Some(dom)) => ticket.window_in(s, &dom),
                    _ => Ok(s.null()),
                }
            } else if source.child.is_some() {
                sh.foreign_window(s, source, (&th, target))
            } else {
                Ok(s.null())
            }
        } else {
            Ok(s.null())
        };
        Ok(value.unwrap_or_else(|_| s.null()))
    })
}

/// `postMessage` on window `target` of `host` (HTML "window post message
/// steps"), from window `source` (`None`: the target itself). The message
/// is cloned into the target's main-world realm now and delivered as a
/// task if the target's origin matches `targetOrigin`.
pub(crate) fn post_message<'s>(
    s: &pyro_js::Scope<'s>,
    a: &pyro_js::Args<'s>,
    source: Option<(Rc<FrameHost>, FrameKey)>,
    host: &Rc<FrameHost>,
    target: FrameKey,
) -> pyro_js::JsResult<()> {
    let (source_host, source) = source.unwrap_or_else(|| (host.clone(), target));
    // Origins compared by key: an opaque origin ("null" serialized) equals only itself. The sender's origin is
    // the one of the document whose script runs (HTML: the incumbent settings object's), not the one the
    // frame shows now: a script of a document the frame left sends as that document.
    let entry = pyro_js::entry_realm();
    let entry_matches_source = entry
        .as_ref()
        .and_then(|r| r.scope().ok())
        .and_then(|sc| sc.global_data::<Window>().and_then(|w| Some((w.frame_host()?, w.frame_key()?))))
        .is_some_and(|(eh, ek)| Rc::ptr_eq(&eh, &source_host) && ek == source);
    let incumbent_key = if entry_matches_source {
        entry.as_ref().and_then(realm_origin_key)
    } else {
        None
    }
    .or_else(|| source_host.with_frame(source, frame_origin_key));
    let call = pyro_webapi::window_message::post_message_args(s, a, incumbent_key.as_deref().unwrap_or("opaque:gone"))?;
    let found = host.with_frame(target, |f| Some((f.page_dom.clone()?, f.main_realm()?.clone(), frame_origin_key(f))));
    // A window whose document is gone receives nothing.
    let Some((page, realm, origin_key)) = found.flatten() else { return Ok(()) };
    let deliver = call.target_origin.allows(&origin_key);
    let window = (!Rc::ptr_eq(&source_host, host) || source != target)
        .then(|| message_source(host, target, &source_host, source));
    pyro_webapi::window_message::send_window_message(
        s,
        call.message,
        call.options,
        &page,
        &realm,
        incumbent_key,
        window,
        deliver,
        call.delegate,
        call.activation,
    )
}

/// The origin key of the document whose script runs in `realm`: its frame's present one while the realm is
/// one of the frame's present realms; else (the document was left) the origin the realm was made with, or a
/// key that equals no origin when that was opaque. `None` for a realm of no frame.
pub(crate) fn realm_origin_key(realm: &pyro_js::Realm) -> Option<String> {
    let scope = realm.scope().ok()?;
    let window = scope.global_data::<Window>()?;
    let (host, key) = (window.frame_host()?, window.frame_key()?);
    if host.owns_realm(key, realm.id()) {
        return host.with_frame(key, frame_origin_key);
    }
    Some(match realm.origin() {
        Some(origin) if origin != "null" => origin,
        _ => "opaque:gone".to_owned(),
    })
}

/// The Document-Isolation-Policy of the document a frame shows (0 when it shows none yet).
pub(crate) fn isolation_of(f: &Frame) -> u8 {
    f.page_dom.as_ref().map_or(0, |dom| dom.document_isolation())
}

impl FrameHost {
    /// Applies Document-Isolation-Policy, agent-cluster keying, `crossOriginIsolated`, and
    /// `SharedArrayBuffer` exposure to `dom` on document creation or commit.
    pub(crate) fn apply_document_isolation(
        &self,
        page: FrameKey,
        dom: &pyro_webapi::PageDom,
        isolation: u8,
        coop_coep_isolated: bool,
        secure: bool,
        dip_secure: bool,
    ) {
        dom.set_document_isolation(isolation);
        let coi_allowed = pyro_webapi::permissions_policy::feature_allowed(dom, "cross-origin-isolated");
        let cluster_isolated = (secure && coop_coep_isolated) || (dip_secure && isolation != 0);
        let cross_origin_isolated = (dip_secure && isolation != 0) || (secure && coi_allowed && coop_coep_isolated);
        if isolation != 0 || cluster_isolated {
            if cluster_isolated {
                dom.set_origin_keyed(true);
            }
            if let Some(key) = self.with_frame(page, |f| agent_cluster_key(self, f, isolation.max(u8::from(cluster_isolated)))) {
                dom.set_window_agent_cluster(self.cluster_group.get(), key);
            }
        }
        dom.set_cross_origin_isolated(cross_origin_isolated);
        if cluster_isolated {
            if let Some(realm) = self.with_frame(page, |f| f.main_realm().cloned()).flatten() {
                if let Ok(scope) = realm.scope() {
                    let _ = pyro_webapi::secure_context::expose_shared_array_buffer(&scope);
                }
            }
        }
    }
}

/// A frame's origin key (`PageDom::origin_key`'s): its tuple origin, or `opaque:<token>`.
/// The key of a document's agent cluster within its browsing context group: its origin when
/// origin-keyed or cross-origin isolated (`isolation != 0`), else its site (`scheme://registrable-domain`).
pub(crate) fn agent_cluster_key(host: &FrameHost, f: &Frame, isolation: u8) -> String {
    if isolation != 0 {
        format!("{}#isolated", frame_origin_key(f))
    } else if f.origin == "null" || host.origin_keyed(&f.origin) || f.page_dom.as_ref().is_some_and(|p| p.origin_keyed()) {
        frame_origin_key(f)
    } else {
        pyro_net::Url::parse(&f.origin)
            .ok()
            .and_then(|url| pyro_net::cookies::partition_key(&url))
            .unwrap_or_else(|| frame_origin_key(f))
    }
}

pub(crate) fn frame_origin_key(f: &Frame) -> String {
    if f.origin == "null" { format!("opaque:{}", f.opaque_origin) } else { f.origin.clone() }
}

pub(crate) struct CrossWindow;
pub(crate) struct CrossWindowData {
    host: std::rc::Weak<FrameHost>,
    /// The accessing frame, when it is in `host`'s page; `None` for a
    /// popup's view of its opener (another page), which is always
    /// cross-origin and whose target is its own top and parent.
    source: Option<FrameKey>,
    /// For a popup's view of its opener: the popup's frame host and frame.
    /// For a `foreign` window: the accessing window's.
    from: Option<(std::rc::Weak<FrameHost>, FrameKey)>,
    target: FrameKey,
    /// A child window of a popup as its opener (`from`, another page) sees
    /// it (`FrameHost::foreign_window`), rather than the popup's opener.
    foreign: bool,
    /// Whether this WindowProxy dynamically switches between same-origin-domain and cross-origin.
    dynamic: bool,
    /// When set on a child frame proxy, dynamic switching only unlocks after `document.domain`
    /// is modified on both windows (preserving cross-origin shielding on same-origin navigation).
    require_domain_modified: bool,
    /// For the stand-in a shielded WindowProxy reaches (`FrameHost::shield_proxy`): the `proxy_key` of the
    /// origin whose scripts hold that proxy. It has no accessor of its own: whichever script of that
    /// origin reads through the proxy is the accessor (`holder_get`).
    holder: Option<String>,
}

impl CrossWindowData {
    /// The running script reached `property` of this window: COOP access reporting.
    fn note_access(&self, property: &str) {
        if !pyro_webapi::coop_reporting_active() {
            return;
        }
        let Some(host) = self.host.upgrade() else { return };
        if let Some(dom) = host.page_dom(self.target) {
            pyro_webapi::note_window_access(&dom, property);
        }
    }

    /// The accessing frame of a read of this stand-in: the fixed one of an ordinary stand-in; for the one a
    /// shielded proxy reaches, the script running now (`holder_incumbent`), which fails when it is not of
    /// the origin that holds that proxy (`Err`: everything is refused).
    fn source_of(&self, host: &Rc<FrameHost>) -> Result<Option<FrameKey>, ()> {
        match &self.holder {
            Some(holder) => holder_incumbent(host, holder).map(Some).ok_or(()),
            None => Ok(self.source),
        }
    }

    /// The accessing window: its frame host and frame.
    fn accessor(&self, host: &Rc<FrameHost>) -> Option<(Rc<FrameHost>, FrameKey)> {
        if let Some(holder) = &self.holder {
            return holder_incumbent(host, holder).map(|key| (host.clone(), key));
        }
        match (self.source, &self.from) {
            (Some(source), _) => Some((host.clone(), source)),
            (None, Some((from, key))) => Some((from.upgrade()?, *key)),
            (None, None) => None,
        }
    }
}

/// The stand-in a shielded proxy of child frame `child`, held by the scripts of origin `holder`, reaches.
fn shield_data(host: &Rc<FrameHost>, child: u64, holder: &str) -> CrossWindowData {
    CrossWindowData {
        host: Rc::downgrade(host),
        source: None,
        from: None,
        target: FrameKey { page: host.page, child: Some(child) },
        foreign: false,
        dynamic: false,
        require_domain_modified: false,
        holder: Some(holder.to_owned()),
    }
}

/// The script reading through a shielded WindowProxy, which has no accessor of its own: the incumbent window,
/// when it is a frame of `host`'s page whose document has the origin (`proxy_key`) `holder` that holds the
/// proxy. A script of any other origin that came to hold it is nobody (`None`): the stand-in refuses it
/// everything.
fn holder_incumbent(host: &Rc<FrameHost>, holder: &str) -> Option<FrameKey> {
    let Some((incumbent_host, key)) = incumbent_window() else {
        // No script entry at all (a promise job after an await, a native task): nobody is known to be
        // running, and the one who reads is a holder, of the proxy's origin (no script of another origin has
        // the proxy). It is that origin's frame that sends and navigates.
        return if pyro_js::entry_realm().is_none() { ambient_holder(host, holder) } else { None };
    };
    if !Rc::ptr_eq(&incumbent_host, host) {
        return None;
    }
    host.with_frame(key, |f| proxy_key(f) == holder).filter(|same| *same).map(|_| key)
}

/// A frame of `host`'s page whose document has the origin `holder`, for a read nobody can be said to make: the
/// top-level one first. None when the frames of that origin do not agree on navigating (one of them is
/// sandboxed from navigating), as a navigation the reader may not make must not be made for it.
fn ambient_holder(host: &Rc<FrameHost>, holder: &str) -> Option<FrameKey> {
    let mut keys: Vec<FrameKey> = vec![FrameKey::from(host.page)];
    keys.extend(host.children.borrow().keys().map(|id| FrameKey { page: host.page, child: Some(*id) }));
    let mut found = None;
    for key in keys {
        if host.with_frame(key, |f| proxy_key(f) == holder) == Some(true) {
            if host.with_frame(key, |f| f.sandbox.navigation_blocked) == Some(true) {
                return None;
            }
            found.get_or_insert(key);
        }
    }
    found
}

/// `location` of a cross-origin window: only `href` (set) and `replace()`.
pub(crate) struct CrossLocation;
pub(crate) struct CrossLocationData {
    host: std::rc::Weak<FrameHost>,
    target: FrameKey,
    /// Base URL of the accessing document, which relative URLs resolve against.
    base: String,
    /// The accessing window's frame, whose sandbox may forbid the navigation.
    source: Option<(std::rc::Weak<FrameHost>, FrameKey)>,
}
impl CrossLocationData {
    fn navigate(&self, value: pyro_js::Value<'_>, replace: bool) -> pyro_js::JsResult<()> {
        let target_host = self.host.upgrade().ok_or(JsError::ContextDestroyed)?;
        // HTML "navigate": a source not allowed by sandboxing to navigate the target throws.
        if let Some((source_host, source)) = self.source.as_ref().and_then(|(h, k)| Some((h.upgrade()?, *k))) {
            let allowed = if Rc::ptr_eq(&source_host, &target_host) {
                // HTML "allowed to navigate": a non-top-level target can only be navigated by
                // an ancestor or a document same-origin with its parent/container document.
                if self.target.child.is_some() {
                    let is_ancestor = {
                        let mut cur = self.target;
                        let mut found = false;
                        while cur.child.is_some() {
                            let parent = source_host.parent_key(cur);
                            if parent == cur {
                                break;
                            }
                            if parent == source {
                                found = true;
                                break;
                            }
                            cur = parent;
                        }
                        found
                    };
                    if !is_ancestor {
                        let parent_origin = source_host.with_frame(source_host.parent_key(self.target), |f| f.origin.clone());
                        let source_origin = source_host.with_frame(source, |f| f.origin.clone());
                        let same_parent_origin = matches!((parent_origin, source_origin), (Some(p), Some(s)) if p != "null" && p == s);
                        if !same_parent_origin {
                            return Err(JsError::dom(
                                "SecurityError",
                                "The frame attempting navigation is not allowed to navigate this cross-origin frame.",
                            ));
                        }
                    }
                }
                let (sticky, activation) = source_host
                    .frame(source)
                    .and_then(|f| f.page_dom)
                    .map_or((false, false), |d| (d.has_sticky_activation(), d.has_transient_activation()));
                let allow_top_by_sandbox = source_host
                    .with_frame(source, |f| {
                        f.sandbox.navigation_blocked
                            && !f.sandbox.top_navigation_blocked
                            && !f.sandbox.top_navigation_needs_activation
                    })
                    .unwrap_or(false);
                if self.target.child.is_none()
                    && source != self.target
                    && !source_host.same_origin(source, self.target)
                    && !sticky
                    && !allow_top_by_sandbox
                {
                    return Err(JsError::dom(
                        "SecurityError",
                        "The frame attempting navigation is not allowed to navigate the top-level browsing context without user activation.",
                    ));
                }
                source_host.allowed_by_sandboxing(source, self.target, activation)
            } else {
                // Another page's navigable (a popup): neither an ancestor nor the source's top.
                !source_host.with_frame(source, |f| f.sandbox.navigation_blocked).unwrap_or(false)
            };
            if !allowed {
                return Err(JsError::dom(
                    "SecurityError",
                    "The frame attempting navigation is sandboxed and is not allowed to navigate this frame.",
                ));
            }
        }
        let nav = target_host.nav(self.target).ok_or(JsError::ContextDestroyed)?;
        crate::nav::navigate_cross_origin(&nav, &self.base, value, replace)
    }
}
impl pyro_js::JsClass for CrossLocation {
    const NAME: &'static str = "CrossOriginLocation";
    type Data = CrossLocationData;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut pyro_js::ClassDef<Self>) {
        def.not_exposed();
        // Every name goes through here (no prototype reads cross-origin).
        // HTML: a cross-origin Location keeps its prototype and takes no new property (patch 0043).
        def.immutable_prototype();
        def.named(true, |s, d, name| {
            // `then` reads undefined, so that a cross-origin location can resolve a promise.
            if name == "then" {
                return Ok(Some(s.undefined()));
            }
            if name != "replace" {
                return Err(JsError::dom(
                    "SecurityError",
                    "Blocked a frame from accessing a cross-origin frame's location.",
                ));
            }
            let data = CrossLocationData {
                host: d.host.clone(),
                target: d.target,
                base: d.base.clone(),
                source: d.source.clone(),
            };
            let replace = s.function("replace", move |s, _, a| {
                a.require(1, "replace")?;
                data.navigate(a.get(0), true)?;
                Ok(s.undefined())
            })?;
            Ok(Some(replace.value()))
        });
        def.named_setter(|_, d, name, value| match name {
            "href" => d.navigate(value, false).map(|()| true),
            _ => Err(JsError::dom("SecurityError", "Blocked a cross-origin location write")),
        });
        def.named_deleter(|_, _, _| Err(JsError::dom("SecurityError", "Blocked a cross-origin location delete")));
    }
}

/// `w.location` of cross-origin window `w`, for the accessing window.
fn cross_location<'s>(
    s: &pyro_js::Scope<'s>,
    w: &CrossWindowData,
    host: &Rc<FrameHost>,
) -> pyro_js::JsResult<pyro_js::Value<'s>> {
    let accessor = w.accessor(host);
    let base = accessor
        .as_ref()
        .and_then(|(h, key)| h.with_frame(*key, |f| f.base_url.clone()))
        .unwrap_or_else(|| "about:blank".into());
    let source = accessor.map(|(h, key)| (Rc::downgrade(&h), key));
    let data = CrossLocationData { host: Rc::downgrade(host), target: w.target, base, source };
    Ok(s.wrap::<CrossLocation>(data, None)?.value())
}
/// `w[index]` of a cross-origin window: its child windows, as the accessing frame sees them.
fn cross_window_indexed<'s>(
    s: &pyro_js::Scope<'s>,
    w: &CrossWindowData,
    index: u32,
) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
    let Some(host) = w.host.upgrade() else { return Ok(None) };
    let child = host.document_tree_child_keys(w.target).get(index as usize).copied();
    let Ok(source) = w.source_of(&host) else {
        return if w.holder.is_some() { Err(JsError::dom("SecurityError", "Blocked cross-origin frame access")) } else { Ok(None) };
    };
    // An index past the child windows is no cross-origin property (HTML CrossOriginPropertyFallback): the
    // stand-in behind a shielded proxy refuses it itself (an ordinary one is behind a Proxy that does).
    if child.is_none() && w.holder.is_some() {
        return Err(JsError::dom("SecurityError", "Blocked cross-origin frame access"));
    }
    match (source, &w.from) {
        (Some(source), _) => child.map(|child| host.window_value(s, source, child)).transpose(),
        (None, Some((from, key))) if w.foreign => {
            let Some(from) = from.upgrade() else { return Ok(None) };
            child.map(|child| host.foreign_window(s, child, (&from, *key))).transpose()
        }
        _ => Ok(None),
    }
}

/// What a cross-origin window answers for the property `name` to the script whose realm `s` is: the stand-in's
/// `named` hook.
fn cross_window_named<'s>(s: &pyro_js::Scope<'s>, w: &CrossWindowData, name: &str) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
        // helpers.js tells which CrossOriginProperty a script reached (COOP access reporting).
        if let Some(property) = name.strip_prefix(pyro_webapi::ACCESS_NOTE) {
            w.note_access(property);
            return Ok(None);
        }
        let Some(host) = w.host.upgrade() else {
            return if name == "closed" { Ok(Some(s.boolean(true))) } else { Err(JsError::ContextDestroyed) };
        };
        // A shielded proxy's stand-in answers its holder origin's scripts only (`holder_incumbent`).
        let source = match w.source_of(&host) {
            Ok(source) => source,
            Err(()) => {
                return match name {
                    "then" => Ok(Some(s.undefined())),
                    "closed" => Ok(Some(s.boolean(!host.has_frame(w.target) || host.container_removed(w.target)))),
                    _ => Err(JsError::dom("SecurityError", "Blocked cross-origin frame access")),
                }
            }
        };
        let value = match (name, source) {
            // `then` reads undefined, so that a cross-origin window can resolve a promise.
            // (HTML CrossOriginGetOwnPropertyHelper: unless a child window is named `then`.)
            ("then", _) => match host.named_child(w.target, "then") {
                Some(child) => host.window_value(s, source.ok_or(JsError::ContextDestroyed)?, child)?,
                None => s.undefined(),
            },
            ("window" | "self" | "frames", None) if w.foreign => {
                let Some((from, key)) = w.from.as_ref().and_then(|(h, k)| Some((h.upgrade()?, *k))) else {
                    return Err(JsError::ContextDestroyed);
                };
                host.foreign_window(s, w.target, (&from, key))?
            }
            ("parent", None) if w.foreign => host.foreign_ancestor(s, w, host.parent_key(w.target))?,
            ("top", None) if w.foreign => host.foreign_ancestor(s, w, host.page.into())?,
            ("window" | "self" | "frames", None) => opener_proxy(s, &host, w.target, w.from.clone())?,
            ("parent", None) => opener_proxy(s, &host, host.parent_key(w.target), w.from.clone())?,
            ("top", None) => opener_proxy(s, &host, host.page.into(), w.from.clone())?,
            ("window" | "self" | "frames", Some(source)) => host.window_value(s, source, w.target)?,
            ("parent", Some(source)) => host.window_value(s, source, host.parent_key(w.target))?,
            ("top", Some(source)) => host.window_value(s, source, host.page.into())?,
            ("length", _) => s.number(host.document_tree_child_count(w.target) as f64),
            ("closed", _) => s.boolean(!host.has_frame(w.target) || host.container_removed(w.target)),
            // A top-level window's opener, as a frame of its page (the popup's iframe reading
            // `parent.opener`) sees it; a frame's own window has none, and a window of another
            // page is not tracked.
            ("opener", Some(source)) if w.target.child.is_none() => host.opener_window_as(s, source)?,
            ("opener", _) => s.null(),
            ("focus", _) => {
                let weak = w.host.clone();
                let target = w.target;
                s.function(name, move |s, _, _| {
                    if let Some(page) = weak.upgrade().and_then(|h| h.page_dom(target)) {
                        pyro_webapi::input::focus_window_from_script(&page, None);
                    }
                    Ok(s.undefined())
                })?
                .value()
            }
            ("close", Some(source)) => {
                let weak = w.host.clone();
                let target = w.target;
                s.function(name, move |s, _, _| {
                    let Some(host) = weak.upgrade() else { return Ok(s.undefined()) };
                    let activation = host
                        .page_dom(source)
                        .is_some_and(|p| p.has_transient_activation());
                    if host.allowed_by_sandboxing(source, target, activation) {
                        if let Some(page) = host.page_dom(target) {
                            pyro_webapi::window::close_window_from_script(&page);
                        }
                    }
                    Ok(s.undefined())
                })?
                .value()
            }
            ("close" | "blur", _) => s.function(name, |s, _, _| Ok(s.undefined()))?.value(),
            ("postMessage", _) => {
                let (weak, target) = (w.host.clone(), w.target);
                let source = w.accessor(&host).map(|(h, key)| (Rc::downgrade(&h), key));
                // A shielded proxy's function is the holder's whoever calls it: the caller is the sender.
                let holder = w.holder.clone();
                s.function(name, move |s, _, a| {
                    let Some(host) = weak.upgrade() else { return Ok(s.undefined()) };
                    let source = match &holder {
                        Some(holder) => match holder_incumbent(&host, holder) {
                            Some(key) => Some((host.clone(), key)),
                            None => return Err(JsError::dom("SecurityError", "Blocked cross-origin frame access")),
                        },
                        None => source.as_ref().and_then(|(h, key)| Some((h.upgrade()?, *key))),
                    };
                    post_message(s, &a, source, &host, target)?;
                    Ok(s.undefined())
                })?
                .value()
            }
            ("location", _) => cross_location(s, w, &host)?,
            _ => match (host.named_child(w.target, name), source) {
                (Some(child), Some(source)) => host.window_value(s, source, child)?,
                (Some(child), None) => opener_proxy(s, &host, child, w.from.clone())?,
                _ => return Err(JsError::dom("SecurityError", "Blocked cross-origin frame access")),
            },
        };
        Ok(Some(value))
}

enum Key<'a> {
    Name(&'a str),
    Index(u32),
}

/// What a script of the origin that holds a shielded WindowProxy reads from it: what the same script reads
/// from the cross-origin window it would be handed for the frame (the stand-in made for its realm, behind the
/// Proxy that gives it every internal method of a cross-origin Window), read in its own realm. Fails for a
/// script that is not of that origin (`holder_incumbent`).
fn holder_read<'s>(
    s: &pyro_js::Scope<'s>,
    w: &CrossWindowData,
    key: Key<'_>,
) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
    let denied = || JsError::dom("SecurityError", "Blocked cross-origin frame access");
    let host = w.host.upgrade().ok_or(JsError::ContextDestroyed)?;
    let source = w.source_of(&host).ok().flatten().ok_or_else(denied)?;
    // HTML CrossOriginGetOwnPropertyHelper: a child window named `then` is what `then` reads.
    if let (Key::Name("then"), Some(child)) = (&key, host.named_child(w.target, "then")) {
        return answer_in_reader(s, source, &host, |reader| host.window_value(reader, source, child).map(Some));
    }
    answer_in_reader(s, source, &host, |reader| {
        let data = CrossWindowData {
            host: Rc::downgrade(&host),
            source: Some(source),
            from: None,
            target: w.target,
            foreign: false,
            dynamic: false,
            require_domain_modified: false,
            holder: None,
        };
        let window = cross_window(reader, data, pyro_js::IdentityKey(0x4652414d45505258, w.target.child.unwrap_or(0)))?;
        let window = window.as_object().ok_or(JsError::ContextDestroyed)?;
        match key {
            Key::Name(name) => window.get(name),
            Key::Index(index) => window.get_index(index),
        }
        .map(Some)
    })
}

/// Runs `answer` for a stand-in a shielded WindowProxy reaches in the realm of the script that reads through
/// the proxy, not in the shield realm that the stand-in lives in: the functions, errors and windows it makes
/// are the reader's own, and nothing of the shield realm reaches the reader through them. The script that
/// reads is the incumbent (`holder_incumbent` checks that it is of the origin that holds the proxy); the
/// shield realm running its own code is nobody.
fn answer_in_reader<'s>(
    s: &pyro_js::Scope<'s>,
    ambient: FrameKey,
    host: &Rc<FrameHost>,
    answer: impl for<'r> FnOnce(&pyro_js::Scope<'r>) -> pyro_js::JsResult<Option<pyro_js::Value<'r>>>,
) -> pyro_js::JsResult<Option<pyro_js::Value<'s>>> {
    let reader = match pyro_js::entry_realm() {
        Some(realm) if realm.id() != s.realm().id() => realm,
        Some(_) => return Err(JsError::dom("SecurityError", "Blocked cross-origin frame access")),
        // No script entry (see `holder_incumbent`): the realm of the frame that stands for the reader.
        None => host.realm(ambient, None)?,
    };
    let reader = reader.scope()?;
    match answer(&reader) {
        Ok(Some(value)) => Ok(Some(pyro_js::Persistent::new(&reader, value).get(s))),
        Ok(None) => Ok(None),
        // The error is made in the reader's realm too.
        Err(e) => Err(JsError::Thrown(Box::new(pyro_js::Persistent::new(&reader, e.to_value(&reader))))),
    }
}

impl pyro_js::JsClass for CrossWindow {
    const NAME: &'static str = "CrossOriginWindow";
    type Data = CrossWindowData;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut pyro_js::ClassDef<Self>) {
        def.not_exposed();
        def.named(true, |s, w, name| {
            if let Some(property) = name.strip_prefix(pyro_webapi::ACCESS_NOTE) {
                w.note_access(property);
                return Ok(None);
            }
            if w.holder.is_some() {
                return holder_read(s, w, Key::Name(name));
            }
            cross_window_named(s, w, name)
        });
        // `frames[i]` of a cross-origin window: its child windows, as the
        // accessing frame sees them.
        def.indexed(|s, w, index| {
            if w.holder.is_some() {
                return holder_read(s, w, Key::Index(index));
            }
            cross_window_indexed(s, w, index)
        });
        def.named_setter(|s, w, name, value| {
            // `w.location = url` navigates it, as `w.location.href = url` does.
            if name == "location" {
                if let Some(host) = w.host.upgrade() {
                    let location = cross_location(s, w, &host)?;
                    let data = s.unwrap::<CrossLocation>(location).ok_or(JsError::ContextDestroyed)?;
                    data.navigate(value, false)?;
                    return Ok(true);
                }
            }
            if name == "opener"
                && w.host.upgrade().is_some_and(|host| !host.has_frame(w.target) || host.container_removed(w.target))
            {
                return Ok(true);
            }
            Err(JsError::dom("SecurityError", "Blocked cross-origin frame write"))
        });
        def.named_deleter(|_, _, _| Err(JsError::dom("SecurityError", "Blocked cross-origin frame delete")));
    }
}

impl Browser {
    pub(crate) fn sync_root(&self, page: PageId) {
        if let Some(p) = self.page(page) {
            // Runs at every checkpoint: compare only after a mutable access,
            // and clone only when the frames differ.
            if !p.root_dirty.replace(false) || p.frames.root.borrow().same_as(&p.main_frame) {
                return;
            }
            let mut frame = p.main_frame.clone();
            let mut root = p.frames.root.borrow_mut();
            if root.loader_id == frame.loader_id {
                for r in &root.realms {
                    if !frame.realms.iter().any(|v| v.realm.id() == r.realm.id()) {
                        frame.realms.push(r.clone());
                    }
                }
            }
            *root = frame;
        }
    }
    /// Snapshot of each live frame, including reached lifecycle milestones.
    pub fn frames(&self, page: PageId) -> Vec<FrameInfo> {
        let Some(p) = self.page(page) else { return Vec::new() };
        p.frames
            .keys()
            .into_iter()
            .filter_map(|key| {
                // Only the snapshot's fields are copied, not the whole frame.
                self.doc(key).map(|d| {
                    let f = &d.main_frame;
                    FrameInfo {
                        id: f.id.clone(),
                        parent: f.parent.clone(),
                        owner: f.owner,
                        url: f.url.clone(),
                        loader_id: f.loader_id.clone(),
                        name: f.name.clone(),
                        origin: f.origin.clone(),
                        network_idle: f.network_idle.clone(),
                        dom_content_loaded: f.dom_content_loaded,
                        loaded: f.loaded,
                        unreachable_url: f.unreachable.as_ref().map(|u| u.url.clone()),
                    }
                })
            })
            .collect()
    }
    /// Whether `realm` belongs to a live (not detached) frame of `page`. No
    /// frame is cloned.
    pub fn has_live_realm(&self, page: PageId, realm: RealmId) -> bool {
        let Some(p) = self.page(page) else { return false };
        self.sync_root(page);
        let holds = |f: &Frame| f.realms.iter().any(|r| r.realm.id() == realm);
        holds(&p.frames.root.borrow()) || p.frames.children.borrow().values().any(|d| holds(&d.main_frame))
    }
    /// Whether `page` has a live frame with this id.
    pub fn has_frame(&self, page: PageId, id: &str) -> bool {
        self.page(page).is_some_and(|p| p.frames.key_of(id).is_some())
    }
    /// Reads the live frame `id` of `page` without cloning it (the borrowed
    /// counterpart of [`Browser::frame`]). `f` must not mutate the browser.
    pub fn with_frame<R>(&self, page: PageId, id: &FrameId, f: impl FnOnce(&Frame) -> R) -> Option<R> {
        let host = &self.page(page)?.frames;
        let key = host.key(id)?;
        if key.child.is_none() {
            self.sync_root(page);
        }
        host.with_frame(key, f)
    }
    /// Reads the live frame of `page` whose document is `document`, root
    /// first, without cloning it. `f` must not mutate the browser.
    pub fn with_frame_of_document<R>(
        &self,
        page: PageId,
        document: &Rc<pyro_webapi::PageDom>,
        f: impl FnOnce(&Frame) -> R,
    ) -> Option<R> {
        let host = &self.page(page)?.frames;
        self.sync_root(page);
        let shows = |frame: &Frame| frame.page_dom.as_ref().is_some_and(|dom| Rc::ptr_eq(dom, document));
        {
            let root = host.root.borrow();
            if shows(&root) {
                return Some(f(&root));
            }
        }
        let children = host.children.borrow();
        children.values().map(|d| &d.main_frame).find(|frame| shows(frame)).map(f)
    }
    /// The page's realm with this id, searching the root frame first. A
    /// handle clone only; no frame is cloned (hot: every `Runtime.*` command).
    pub fn realm_in_page(&self, page: PageId, realm: RealmId) -> Option<Realm> {
        let p = self.page(page)?;
        let find = |f: &Frame| f.realms.iter().find(|r| r.realm.id() == realm).map(|r| r.realm.clone());
        if let Some(r) = find(&p.main_frame) {
            return Some(r);
        }
        p.frames.children.borrow().values().find_map(|d| find(&d.main_frame))
    }
    /// Owned snapshot with cloned realm and PageDom handles; never a live registry borrow.
    pub fn frame(&self, page: PageId, id: &FrameId) -> Option<Frame> {
        let key = self.page(page)?.frames.key(id)?;
        if key.child.is_none() {
            self.sync_root(page);
            self.page(page)?.frames.frame(key)
        } else {
            self.doc(key).map(|d| d.main_frame.clone())
        }
    }
    /// Whether `page` has any frame besides its main one.
    pub fn has_child_frames(&self, page: PageId) -> bool {
        self.page(page).is_some_and(|p| p.frames.has_children())
    }
    pub fn frame_of_owner(&self, page: PageId, owner: NodeId) -> Option<FrameId> {
        let host = &self.page(page)?.frames;
        host.owner(owner).and_then(|key| host.with_frame(key, |f| f.id.clone()))
    }
    pub fn isolated_world_in_frame(&mut self, page: PageId, id: &FrameId, name: &str) -> Result<Realm, JsError> {
        let host = self.page(page).ok_or(JsError::ContextDestroyed)?.frames.clone();
        let key = host.key(id).ok_or(JsError::ContextDestroyed)?;
        let realm = host.realm(key, Some(name))?;
        if key.child.is_none() {
            self.page_mut(page).expect("page").main_frame.realms = host.root.borrow().realms.clone();
        }
        Ok(realm)
    }
    pub fn navigate_frame(&mut self, page: PageId, id: &FrameId, opts: NavigateOpts) -> Result<LoaderId, JsError> {
        let key = self.page(page).and_then(|p| p.frames.key(id)).ok_or(JsError::ContextDestroyed)?;
        self.navigate_frame_with_handling(key, opts, HistoryHandling::Replace)
    }
    pub(crate) fn finish_blank_document(&mut self, key: FrameKey) {
        let Some(mut state) = self.doc_mut(key) else { return };
        if state.main_frame.dom_content_loaded {
            return;
        }
        state.main_frame.dom_content_loaded = true;
        let frame = state.main_frame.clone();
        drop(state);
        self.sync_root(key.page);
        if let Some(dom) = frame.page_dom {
            pyro_webapi::lifecycle::dom_content_loaded(&dom, dom.document());
        }
        self.emit(
            key.page,
            PageEvent::FrameDomContentLoaded {
                frame_id: frame.id,
                loader_id: frame.loader_id,
                timestamp: self.timestamp(),
            },
        );
        self.maybe_fire_load(key);
    }
    pub(crate) fn process_iframe_attributes(&mut self, key: FrameKey, loader: Option<&LoaderId>, stops: u64, queued_nav_seq: Option<u64>, queued_completely_loaded: bool, queued_sandbox: Option<Sandbox>, queued_user_activated: bool) {
        let Some(host) = self.page(key.page).map(|p| p.frames.clone()) else { return };
        // The cancel marker belongs to this queued processing: taken before any early return, so
        // a stale one cannot swallow a later lazy navigation of the frame.
        let (lazy_cancelled, from_fragment) = {
            let mut cancelled = host.lazy_cancelled.borrow_mut();
            let from_list = cancelled.iter().position(|k| *k == key).map(|i| cancelled.remove(i)).is_some();
            let from_fragment = self.doc(key).is_some_and(|d| d.nav.attributes_run.get() <= d.nav.lazy_cancel_before.get());
            (from_list || from_fragment, from_fragment)
        };
        let Some(frame) = host.frame(key).filter(|f| {
            loader.is_none_or(|l| &f.loader_id == l)
                || f.unreachable.is_some()
                || host.lazy_approved.borrow().iter().any(|(k, _)| *k == key)
        }) else {
            return;
        };
        let Some(owner) = frame.owner else { return };
        let Some(parent) = frame.parent.as_ref().and_then(|id| host.key(id)).and_then(|key| host.frame(key)) else {
            return;
        };
        if !host.dom.borrow().is_connected(owner).unwrap_or(false) {
            return;
        }
        let Some(lazy_request) = self.defer_lazy_frame(&host, key, owner, parent.page_dom.as_deref(), lazy_cancelled) else {
            if from_fragment && self.doc(key).is_some_and(|d| !d.main_frame.dom_content_loaded && d.nav.is_initial_blank()) {
                self.finish_blank_document(key);
            }
            return;
        };
        host.attribute_navigation.borrow_mut().push(key);
        let (srcdoc, src, src_base, encoded_src) = {
            let dom = host.dom.borrow();
            // An `<object>` hosting a document navigates to its `data`, an `<embed>` to its `src`
            // (neither has `srcdoc`).
            let embedded = dom.is_document_object(owner);
            let object = embedded && dom.element(owner).is_ok_and(|e| &*e.name.local == "object");
            (
                dom.get_attribute(owner, "srcdoc").ok().flatten().filter(|_| !embedded).map(str::to_owned),
                dom.get_attribute(owner, if object { "data" } else { "src" }).ok().flatten().map(str::to_owned),
                // `<base href>` aware.
                crate::loader::node_base_url(&dom, owner),
                // HTML "encoding-parse a URL": the query in the container document's encoding.
                dom.get_attribute(owner, if object { "data" } else { "src" })
                    .ok()
                    .flatten()
                    .map(|raw| pyro_webapi::html::resolve_url(&dom, owner, raw)),
            )
        };
        let result = if let Some(html) = srcdoc {
            if queued_nav_seq.is_some()
                && self.doc(key).and_then(|d| d.main_frame.page_dom.as_ref().map(|dom| dom.navigation_started()))
                    != queued_nav_seq
            {
                Ok(())
            } else {
                let completely_loaded = queued_completely_loaded
                    && frame.loaded
                    && frame.page_dom.as_ref().is_none_or(|dom| dom.is_completely_loaded());
                let handling = if completely_loaded { HistoryHandling::Push } else { HistoryHandling::Replace };
                let mut canceled = false;
                if parent.origin == frame.origin {
                    if let Some(nav) = host.nav(key) {
                        let kind = if handling == HistoryHandling::Replace { "replace" } else { "push" };
                        if matches!(nav.navigate_event(kind, "about:srcdoc", true), crate::nav::NavigateDecision::Cancel) {
                            canceled = true;
                        }
                    }
                }
                if canceled {
                    Ok(())
                } else {
                    let about_base = parent
                        .page_dom
                        .as_ref()
                        .and_then(|d| d.dom.borrow().document_base_url(d.document()).ok().map(str::to_owned));
                    self.begin_srcdoc(key, frame.id.clone(), "about:srcdoc".into(), html, parent.url, about_base, None, None, NavigationReason::InitialFrameNavigation, handling).map(|_| ())
                }
            }
        } else {
            let has_src = src.is_some();
            let raw = src.unwrap_or_default();
            let url = if raw.trim().is_empty() {
                "about:blank".to_string()
            } else if let Some(encoded) = encoded_src.filter(|_| src_base.is_some()) {
                encoded
            } else {
                url::Url::parse(src_base.as_deref().unwrap_or(&parent.base_url))
                    .and_then(|u| u.join(&raw))
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| raw.clone())
            };
            // A lazy iframe the check let go navigates to what its attributes said when processed.
            let url = lazy_request.as_ref().map_or(url, |r| r.url.clone());
            let url = if url::Url::parse(&url).is_ok_and(|p| pyro_net::is_potentially_dangling_markup(&raw, &p)) {
                "about:blank".to_string()
            } else {
                url
            };
            if let Some(source) = crate::bindings::javascript_url_source(&url) {
                // If another navigation (e.g. a form submission targeting this iframe) was already
                // started after these attributes were queued, cancel this `javascript:` navigation.
                if queued_nav_seq.is_some()
                    && self.doc(key).and_then(|d| d.main_frame.page_dom.as_ref().map(|dom| dom.navigation_started())) != queued_nav_seq
                {
                    return;
                }
                // HTML "navigate to a javascript: URL" with initialInsertion: a task runs the
                // Trusted Types pre-navigation check and the script in the frame's initial
                // document, which stays; its load follows. Author code in that check (a default
                // policy) may remove the container: then nothing runs and no load is fired.
                let parent_key = frame.parent.as_ref().and_then(|id| host.key(id));
                // CSP: the URL is checked against the inserting document's policies (the
                // navigation's initiator), snapshotted now.
                let initiator =
                    parent_key.and_then(|k| host.page_dom(k)).map(|dom| pyro_webapi::csp::NavigationInitiator::of(&dom).on(owner));
                let js_url = url.clone();
                // The frame holds its parent's `load` until the script has run and its string
                // result (a new document) has begun: the parent's `load` sees that document.
                if let Some(mut doc) = self.doc_mut(key) {
                    doc.pending_frame_attributes += 1;
                }
                let nav_seq = self
                    .doc(key)
                    .and_then(|d| d.main_frame.page_dom.as_ref().map(|dom| dom.navigation_started()));
                // `document.open()` on the frame's document since the attributes were queued stops
                // loading: the javascript: URL is dropped (WPT
                // document-open-cancels-javascript-url-navigation). One before then does not.
                self.sched.post(pyro_runtime::TaskSource::Navigation, move |b| {
                    if let Some(mut doc) = b.doc_mut(key) {
                        doc.pending_frame_attributes = doc.pending_frame_attributes.saturating_sub(1);
                    }
                    if b.doc(key).is_some_and(|d| {
                        d.nav.stop_count() != stops
                            || d.main_frame.page_dom.as_ref().map(|dom| dom.navigation_started()) != nav_seq
                    }) {
                        return;
                    }
                    let connected = |b: &Browser| {
                        b.page(key.page).is_some_and(|p| p.frames.dom.borrow().is_connected(owner).unwrap_or(false))
                    };
                    let Some(doc) = b.doc(key) else { return };
                    let realm = doc.main_frame.main_realm().cloned();
                    drop(doc);
                    // The check runs under the inserting document's policies (the request's
                    // policy container is snapshotted from it).
                    let checker = parent_key.and_then(|k| b.doc(k)).and_then(|d| {
                        Some((d.main_frame.main_realm().cloned()?, d.main_frame.page_dom.clone()?))
                    });
                    // A string result replaces the initial document (HTML "evaluate a javascript: URL").
                    let mut result = None;
                    let same_origin_domain = parent_key.is_some_and(|pk| {
                        b.page(key.page).is_some_and(|p| p.frames.same_origin_domain(pk, key))
                    });
                    // CSP `script-src-elem` of the initiator first, then the target frame (so an
                    // initiator block fires on the embedding document rather than the embedee).
                    let allowed = same_origin_domain
                        && initiator.as_ref().is_none_or(|i| i.allows_javascript_url(&js_url))
                        && b.doc(key).and_then(|d| d.main_frame.page_dom.clone()).is_none_or(|dom| {
                            let same_doc = initiator.as_ref().is_some_and(|i| Rc::ptr_eq(&i.page, &dom));
                            same_doc || pyro_webapi::csp::NavigationInitiator::of(&dom).allows_javascript_url(&js_url)
                        });
                    if let (true, Some(realm), Some((parent_realm, parent_dom))) = (allowed, realm, checker) {
                        if let (Ok(scope), Ok(parent_scope)) = (realm.scope(), parent_realm.scope()) {
                            let script = pyro_webapi::trusted_types::javascript_url_script(&parent_scope, &parent_dom, &source);
                            if !connected(b) {
                                return;
                            }
                            if let Some(script) = script {
                                result = javascript_url_result(&scope, &script);
                            }
                        }
                    }
                    if connected(b) {
                        match result {
                            Some(html) => {
                                if b.begin_javascript_result(key, html).is_err() {
                                    b.finish_blank_document(key);
                                }
                            }
                            None => b.finish_blank_document(key),
                        }
                    }
                });
                Ok(())
            } else if frame.unreachable.is_none()
                && host.nav(key).is_some_and(|nav| {
                // The container's document initiates: one of another origin than the frame's
                // document does not make the frame's own URL a replace (it cannot see it).
                let source =
                    crate::nav::NavigateSource { cross_origin: parent.origin != frame.origin, ..Default::default() };
                nav.navigate_to_fragment_from(&url, &source)
            }) {
                // HTML "navigate an iframe or frame": the document's own URL with another fragment
                // is a fragment navigation of it (`src="about:blank#1"` on an initial about:blank).
                // For a container of another origin Chrome also fires the container's load, as if
                // the frame had loaded (crbug.com/1248444: the embedder must not learn that the
                // frame stayed on that document).
                if parent.origin != frame.origin {
                    if let Some(parent_dom) = parent.page_dom.clone() {
                        let loader = frame.loader_id.clone();
                        self.sched.post(pyro_runtime::TaskSource::DomManipulation, move |b| {
                            // Not for a container removed since, or whose frame has begun
                            // another navigation (that one fires the load).
                            let current = b.page(key.page).is_some_and(|p| {
                                p.frames.frame(key).is_some_and(|f| f.loader_id == loader)
                                    && p.frames.dom.borrow().is_connected(owner).unwrap_or(false)
                            }) && b.doc(key).is_some_and(|d| d.pending_loader.is_none());
                            if current {
                                pyro_webapi::lifecycle::resource_loaded(&parent_dom, owner, true);
                            }
                        });
                    }
                }
                Ok(())
            } else if url == "about:blank" && frame.url == "about:blank" && !frame.dom_content_loaded {
                // A script that opened the initial document since (append,
                // then `contentDocument.open()`) finishes it with `close()`.
                if host.nav(key).map_or(true, |nav| nav.is_initial_blank()) {
                    if let (true, Some(dom)) = (has_src, &frame.page_dom) {
                        dom.note_blank_requested();
                    }
                    self.finish_blank_document(key);
                }
                Ok(())
            } else {
                // The container's `referrerpolicy`, else its document's policy (the request's client).
                // Only block ancestor-URL navigation once the frame has left its initial
                // `about:blank` document (so freshly created nested iframes like `A1 -> B1 -> B2`
                // still load `B2.src`, while `src-repeated-in-ancestor` does not re-navigate).
                if !host.nav(key).is_none_or(|nav| nav.is_initial_blank())
                    && url.split('#').next() != Some("about:blank")
                {
                    let mut ancestor = host.parent_key(key);
                    loop {
                        if host.nav(ancestor).is_some_and(|nav| nav.url().split('#').next() == url.split('#').next()) {
                            return;
                        }
                        let next = host.parent_key(ancestor);
                        if next == ancestor {
                            break;
                        }
                        ancestor = next;
                    }
                }
                let referrer_policy = match &lazy_request {
                    Some(r) => r.referrer_policy,
                    None => crate::loader::container_referrer_policy(&host.dom.borrow(), owner, parent.page_dom.as_deref()),
                };
                // HTML "navigate an iframe or frame": "replace" while the frame's document is
                // not completely loaded (its `load` and `pageshow` handlers still run, after
                // the frame counts as loaded), else "auto", a push (which leaving the initial
                // about:blank document still makes a replace). An `<object>` or `<embed>`
                // always replaces.
                let completely_loaded = queued_completely_loaded
                    && frame.loaded
                    && frame.page_dom.as_ref().is_none_or(|dom| dom.is_completely_loaded());
                let handling = if completely_loaded && !host.dom.borrow().is_document_object(owner) {
                    HistoryHandling::Push
                } else {
                    HistoryHandling::Replace
                };
                // HTML "navigate": a push to the document's own URL becomes a replace only for an
                // initiator of the same origin, which can see that URL (WPT navigating-across-documents/
                // navigate-cross-origin-iframe-to-same-url).
                if handling == HistoryHandling::Push && parent.origin != frame.origin {
                    if let Some(nav) = host.nav(key) {
                        nav.keep_push_to_same_url();
                    }
                }
                if let Some(mut doc) = self.doc_mut(key) {
                    doc.committing_sandbox = queued_sandbox;
                }
                let trimmed_raw = raw.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\r' | ' ' | '\x0C'));
                if trimmed_raw.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                    && trimmed_raw.contains(['\n', '\r', '\t'])
                    && url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                {
                    self.pending_data_urls.retain(|(k, _, _)| *k != key);
                    self.pending_data_urls.push((key, url.clone(), trimmed_raw.to_owned()));
                }
                self.navigate_frame_with_handling(
                    key,
                    NavigateOpts {
                        post: None,
                        url,
                        reason: NavigationReason::InitialFrameNavigation,
                        cdp_request_id: None,
                        referrer: parent.navigation_referrer(),
                        referrer_policy,
                        // The embedding document starts a frame's `src` navigation.
                        initiator_origin: Some(parent.origin.clone()),
                        initiator_document: None,
                        // (Its policies are the parent's, which a local-scheme document takes by default.)
                        initiator_csp: None,
                        initiator_base_url: parent
                            .page_dom
                            .as_ref()
                            .and_then(|d| d.dom.borrow().document_base_url(d.document()).ok().map(str::to_owned)),
                        user_activated: Some(queued_user_activated),
                    },
                    handling,
                )
                .map(|_| ())
            }
        };
        {
            let mut navigating = host.attribute_navigation.borrow_mut();
            if let Some(i) = navigating.iter().rposition(|k| *k == key) {
                navigating.remove(i);
            }
        }
        if let Err(e) = result {
            if let Some(realm) = host.frame(key).and_then(|f| f.main_realm().cloned()) {
                if let Ok(scope) = realm.scope() {
                    scope.report_exception(&e);
                }
            }
        }
    }
}

impl Browser {
    /// HTML "will lazy load element steps" for an iframe (`loading=lazy`, scripting enabled in
    /// its document): its navigation (`src`, `srcdoc` or a `javascript:` URL) waits for the lazy
    /// load check, the frame staying on its complete initial `about:blank`, which holds up no
    /// `load`. `None` when it is deferred; else navigate now, with the request fixed when the
    /// attributes were first processed if the check let a deferred frame go.
    fn defer_lazy_frame(
        &mut self,
        host: &Rc<FrameHost>,
        key: FrameKey,
        owner: NodeId,
        parent_dom: Option<&pyro_webapi::PageDom>,
        cancelled: bool,
    ) -> Option<Option<LazyFrameRequest>> {
        let lazy = {
            let dom = host.dom.borrow();
            let attr = |name| dom.get_attribute(owner, name).ok().flatten().map(str::trim);
            is_lazy_iframe(&dom, owner)
                && (attr("srcdoc").is_some()
                    || attr("src").is_some_and(|src| !src.is_empty() && !src.eq_ignore_ascii_case("about:blank")))
        } && parent_dom.is_some_and(|d| !d.scripting_disabled());
        // A deferred frame that stopped being lazy (`loading` set to eager) was approved by
        // `resume_lazy_frames`: it navigates to the request it fixed, not to the live attributes.
        let take_request = |host: &FrameHost| {
            let mut approved = host.lazy_approved.borrow_mut();
            let i = approved.iter().position(|(k, _)| *k == key)?;
            approved.remove(i);
            let mut requests = host.lazy_requests.borrow_mut();
            let request = requests.iter().position(|(k, _)| *k == key).map(|i| requests.remove(i).1);
            Some(request)
        };
        // The approval's own processing is the one queued for it; one queued before it (a `src`
        // set since) is a new processing that fixes a new request, which the approval's
        // processing then navigates to.
        let approval_pending = {
            let run = self.doc(key).map_or(u64::MAX, |d| d.nav.attributes_run.get());
            host.lazy_approved.borrow().iter().any(|(k, ordinal)| *k == key && run < *ordinal)
        };
        if !lazy {
            let req = take_request(&**host).flatten();
            if let Some(mut d) = self.doc_mut(key) {
                d.lazy_navigation = req.is_some();
            }
            return Some(req);
        }
        // Navigated otherwise first (before this queued processing ran): no lazy load, and this
        // processing navigates nowhere.
        if cancelled {
            if let Some(mut d) = self.doc_mut(key) {
                d.lazy_navigation = false;
            }
            return None;
        }
        if !approval_pending {
            if let Some(request) = take_request(&**host) {
                if let Some(mut d) = self.doc_mut(key) {
                    d.lazy_navigation = true;
                }
                return Some(request);
            }
        }
        // The request is made now (HTML "process the iframe attributes"): its URL against the
        // base URL of now, the container's referrer policy of now. A later `<base href>` or
        // `referrerpolicy` change does not reach the fetch the lazy load check starts.
        let request = {
            let dom = host.dom.borrow();
            dom.get_attribute(owner, "src").ok().flatten().map(|raw| LazyFrameRequest {
                url: pyro_webapi::html::resolve_url(&dom, owner, raw),
                referrer_policy: crate::loader::container_referrer_policy(&dom, owner, parent_dom),
            })
        };
        {
            let mut requests = host.lazy_requests.borrow_mut();
            requests.retain(|(k, _)| *k != key);
            if let Some(request) = request {
                requests.push((key, request));
            }
        }
        if approval_pending {
            return None;
        }
        {
            if let Some(d) = self.doc(key) {
                d.nav.lazy_deferred_run.set(d.nav.attributes_run.get());
            }
            let mut pending = host.lazy_frames.borrow_mut();
            match pending.iter_mut().find(|(k, _)| *k == key) {
                // A new navigation while deferred: checked again.
                Some(entry) => entry.1 = None,
                None => pending.push((key, None)),
            }
        }
        let loader = self.doc_mut(key).map(|mut doc| {
            doc.main_frame.dom_content_loaded = true;
            doc.main_frame.loaded = true;
            doc.main_frame.loader_id.clone()
        });
        if let Some(loader) = loader {
            self.start_pending_refresh(key, loader);
        }
        None
    }

    /// HTML "navigate" clears the container's lazy load resumption steps: a lazy iframe navigated
    /// other than by its attribute processing (a link, `location`, a reload, `window.open`)
    /// loses its pending lazy load, including one whose queued processing has not run yet.
    pub(crate) fn cancel_lazy_frame(&mut self, key: FrameKey) {
        if key.child.is_none() {
            return;
        }
        let Some(host) = self.page(key.page).map(|p| p.frames.clone()) else { return };
        if host.attribute_navigation.borrow().contains(&key) {
            return;
        }
        let Some(owner) = host.frame(key).and_then(|f| f.owner) else { return };
        if !is_lazy_iframe(&host.dom.borrow(), owner) {
            return;
        }
        host.lazy_frames.borrow_mut().retain(|(k, _)| *k != key);
        let was_approved = {
            let mut approved = host.lazy_approved.borrow_mut();
            let had = approved.iter().any(|(k, _)| *k == key);
            approved.retain(|(k, _)| *k != key);
            had
        };
        host.lazy_requests.borrow_mut().retain(|(k, _)| *k != key);
        if let Some(mut d) = self.doc_mut(key) {
            d.lazy_navigation = false;
        }
        // A script navigation cancels the processings queued when it was asked for (not one a
        // `src` set since queued: WPT iframe-loading-lazy-nav-location-replace-set-src). Tasks
        // run in order, so those have usually run (and deferred into `lazy_frames`, cleared
        // above) by the time its task navigates.
        let (pending, approved_in_limit) = self.doc(key).map_or((false, false), |d| {
            match d.nav.lazy_cancel_limit.get() {
                Some(limit) => (d.nav.attributes_run.get() < limit, d.nav.lazy_deferred_run.get() <= limit),
                None => (d.pending_frame_attributes > 0, false),
            }
        });
        if pending || (was_approved && approved_in_limit) {
            let mut cancelled = host.lazy_cancelled.borrow_mut();
            if !cancelled.contains(&key) {
                cancelled.push(key);
            }
        }
    }

    /// The deferred lazy iframes that stopped being lazy, or that intersect the viewport expanded
    /// by the lazy load margin once their document's `load` has fired, navigate (their
    /// attributes are processed again, with what they say then).
    pub(crate) fn resume_lazy_frames(&mut self, host: &Rc<FrameHost>) {
        if host.lazy_frames.borrow().is_empty() {
            return;
        }
        let pending: Vec<(FrameKey, Option<LazyFrameStamp>)> = host.lazy_frames.borrow().clone();
        for (key, checked) in pending {
            let Some((owner, loader_id)) = host.with_frame(key, |f| (f.owner, f.loader_id.clone())) else {
                host.lazy_frames.borrow_mut().retain(|(k, _)| *k != key);
                continue;
            };
            let Some(owner) = owner else { continue };
            let parent_key = host.parent_key(key);
            let Some((parent_loaded, parent_dcl, Some(parent_dom))) = self
                .doc(parent_key)
                .map(|d| (d.main_frame.loaded, d.main_frame.dom_content_loaded, d.main_frame.page_dom.clone()))
            else {
                continue;
            };
            let (connected, lazy) = {
                let dom = host.dom.borrow();
                (dom.is_connected(owner).unwrap_or(false), is_lazy_iframe(&dom, owner))
            };
            if !connected {
                continue;
            }
            if lazy && !parent_loaded {
                if self.stylesheets_block_scripts(parent_key) {
                    continue;
                }
                if !parent_dcl
                    && !parent_dom.dom.try_borrow().is_ok_and(|dom| parent_dom.layout().style().engine_current(&dom))
                {
                    continue;
                }
            }
            // Checked again only when the parent's DOM, style, viewport or scroll offsets changed.
            let stamp = (parent_dom.layout().observation_stamp(&parent_dom.dom.borrow()), parent_loaded, lazy);
            if checked == Some(stamp) {
                continue;
            }
            let go = !lazy || pyro_webapi::intersection_observer::lazy_load_intersects(&parent_dom, owner);
            if !go {
                let stamp = (parent_dom.layout().observation_stamp(&parent_dom.dom.borrow()), parent_loaded, lazy);
                if let Some(entry) = host.lazy_frames.borrow_mut().iter_mut().find(|(k, _)| *k == key) {
                    entry.1 = Some(stamp);
                }
                continue;
            }
            // In a task, as the attribute processing it resumes.
            host.approve_lazy_frame(key, loader_id);
        }
    }

    /// Loads `html`, the `srcdoc` of the iframe of `key`, as its document
    /// `about:srcdoc` (the initial navigation, and a navigation to
    /// `about:srcdoc` such as `location.reload()` of that document).
    pub(crate) fn begin_srcdoc(
        &mut self,
        key: FrameKey,
        frame_id: FrameId,
        url: String,
        html: String,
        referrer: String,
        about_base_url: Option<String>,
        referrer_policy: Option<pyro_net::ReferrerPolicy>,
        initiator_csp: Option<std::sync::Arc<pyro_webapi::csp::InheritedCsp>>,
        reason: NavigationReason,
        history: HistoryHandling,
    ) -> Result<LoaderId, JsError> {
        let loader = LoaderId(format!("{:032X}", self.next()));
        let policy = if history == HistoryHandling::Traverse {
            referrer_policy.or_else(|| crate::loader::parent_referrer_policy(self, key))
        } else {
            crate::loader::parent_referrer_policy(self, key)
        };
        let opts = NavigateOpts {
            post: None,
            url,
            reason,
            cdp_request_id: None,
            referrer: Some(referrer),
            referrer_policy: None,
            // `about:srcdoc` is no request.
            initiator_origin: None,
            initiator_document: None,
            initiator_csp,
            initiator_base_url: about_base_url,
            user_activated: None,
        };
        self.emit(
            key.page,
            PageEvent::FrameNavigate {
                frame_id,
                loader_id: loader.clone(),
                url: opts.url.clone(),
                reason: opts.reason,
                cdp_request_id: None,
            },
        );
        // CSP Embedded Enforcement: a srcdoc document accepts its frame's required policy (a local
        // scheme), enforces it and keeps it for its own frames, as a fetched document does.
        let requirement = crate::csp_embedded::requirement(self, key, &opts.url);
        let resource = Resource {
            url: opts.url.clone(),
            status: 200,
            mime: "text/html".into(),
            charset: None,
            multipart_boundary: None,
            body: html.into_bytes().into(),
            immutable_local: false,
            content_disposition: None,
            header_csp: None,
            allow_csp_from: None,
            refresh: None,
            content_language: None, content_dpr: None,
            last_modified: None,
            reporting_endpoints: None, permissions_policy: None,
            connection_allowlist: None,
            link_fetches: Vec::new(),
            integrity_headers: None, integrity_policy: None,
            x_frame_options: None,
            allow_connection_allowlist_from: None,
            dictionary_links: Vec::new(),
            speculation_rules: Vec::new(),
            no_vary_search: None,
            credentialed_prerender: false,
            prerender_cross_origin_frames: false,
            cache_control_no_store: false,
            activation_beacon: None,
            accept_ch: None,
            referrer_policy: policy,
            origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
            embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
            embedder_reporting: Default::default(),
            coop: Vec::new(),
            sent_referrer: None,
            timing: None,
            partial: None,
            nosniff: false,
            opaque: false,
            cors_same_origin: false,
        };
        let (resource, enforce) =
            crate::csp_embedded::judge(self, key, requirement.as_ref(), resource).map_err(JsError::type_error)?;
        // Connection-Allowlist embedded enforcement: likewise, its creator's allowlist plus the requirement.
        let required_allowlist = crate::ca_embedded::requirement(self, key);
        let resource =
            crate::ca_embedded::judge(self, key, required_allowlist.as_deref(), resource).map_err(JsError::type_error)?;
        self.prepare_required_csp(key, requirement.map(|r| r.policy), enforce);
        let required_dp = self.document_policy_requirement(key);
        if let Some(mut p) = self.doc_mut(key) {
            p.committing_required_document_policy = required_dp;
        }
        self.begin_document(key, &opts, loader.clone(), resource, history)?;
        if !matches!(history, HistoryHandling::Traverse) {
            if let Some(d) = self.doc(key) {
                d.nav.set_current_local_referrer_policy(policy);
            }
        }
        Ok(loader)
    }

    /// HTML "evaluate a javascript: URL" whose result is a string: the string is the frame's
    /// new document, HTML in UTF-8 at the URL of the document it replaces, which it replaces in
    /// session history.
    pub(crate) fn begin_javascript_result(&mut self, key: FrameKey, html: String) -> Result<LoaderId, JsError> {
        let host = self.page(key.page).map(|p| p.frames.clone()).ok_or(JsError::ContextDestroyed)?;
        let frame = host.frame(key).ok_or(JsError::ContextDestroyed)?;
        // HTML "navigate to a javascript: URL" with a string result navigates the frame: the
        // navigation it had under way (a slower document still fetching) is aborted.
        self.cancel_pending_document(key);
        // CSP: the result has the policies of the document it replaces (HTML "evaluate a
        // javascript: URL": that document's policy container), taken as its commit begins.
        self.csp_inherit_next = frame.page_dom.as_ref().map(|dom| (key, pyro_webapi::csp::InheritedCsp::of(dom)));
        // With them the flags of their `sandbox` directive: a CSP-sandboxed document's result
        // stays sandboxed, its origin opaque.
        self.csp_sandbox_next = self.doc(key).and_then(|d| d.csp_sandbox).map(|flags| (key, flags));
        let loader = LoaderId(format!("{:032X}", self.next()));
        // HTML "evaluate a javascript: URL": the new document's referrer is the replaced
        // document's (not the navigation initiator's URL), kept as it is.
        let referrer = frame.page_dom.as_ref().map(|dom| dom.document_referrer()).filter(|r| !r.is_empty());
        let opts = NavigateOpts {
            post: None,
            url: frame.url.clone(),
            reason: NavigationReason::Script,
            cdp_request_id: None,
            referrer_policy: referrer.as_ref().map(|_| pyro_net::ReferrerPolicy::UnsafeUrl),
            referrer,
            // The result of a `javascript:` URL replaces the document in place: no request.
            initiator_origin: None,
            initiator_document: None,
            initiator_csp: None,
            initiator_base_url: None,
            user_activated: None,
        };
        self.emit(
            key.page,
            PageEvent::FrameNavigate {
                frame_id: frame.id.clone(),
                loader_id: loader.clone(),
                url: opts.url.clone(),
                reason: opts.reason,
                cdp_request_id: None,
            },
        );
        // CSP Embedded Enforcement: the string's document replaces the frame's current one in
        // place and keeps the requirement that document had (it enforces nothing more: the
        // document it replaces already enforced it, and its policies are what the result has).
        let required_csp = self.doc(key).and_then(|d| d.required_csp.clone());
        self.prepare_required_csp(key, required_csp, None);
        let begun = self.begin_document(
            key,
            &opts,
            loader.clone(),
            Resource {
                url: opts.url.clone(),
                status: 200,
                mime: "text/html".into(),
                charset: Some("utf-8".into()),
                multipart_boundary: None,
                body: html.into_bytes().into(),
                immutable_local: false,
                content_disposition: None,
                header_csp: None,
                allow_csp_from: None,
                refresh: None,
                content_language: None, content_dpr: None,
                last_modified: None,
                reporting_endpoints: None, permissions_policy: None,
                connection_allowlist: None,
                link_fetches: Vec::new(),
                integrity_headers: None, integrity_policy: None,
                x_frame_options: None,
                allow_connection_allowlist_from: None,
                dictionary_links: Vec::new(),
                speculation_rules: Vec::new(),
                no_vary_search: None,
                credentialed_prerender: false,
                prerender_cross_origin_frames: false,
                cache_control_no_store: false,
                activation_beacon: None,
                accept_ch: None,
                referrer_policy: frame
                    .page_dom
                    .as_ref()
                    .map(|dom| dom.referrer_policy())
                    .or_else(|| crate::loader::parent_referrer_policy(self, key)),
                origin_agent_cluster: false, force_load_at_top: false, js_profiling: false, doc_policy: Default::default(), isolation_policy: 0, ephemeral_jar: false,
                embedder_policy: pyro_net::EmbedderPolicy::UnsafeNone,
                embedder_reporting: Default::default(),
                // The result inherits the replaced document's Cross-Origin-Opener-Policy.
                coop: if key.child.is_none() { host.coop_inherited(&opts.url) } else { Vec::new() },
                sent_referrer: None,
                timing: None,
                partial: None,
                nosniff: false,
                opaque: false,
                cors_same_origin: false,
            },
            HistoryHandling::Replace,
        );
        // (Taken by that commit, unless it failed first.)
        self.csp_inherit_next = None;
        self.csp_sandbox_next = None;
        begun?;
        if self.current_loader(key).as_ref() == Some(&loader) {
            self.continue_parsing(key);
        }
        Ok(loader)
    }

    /// The `srcdoc` of the connected iframe that holds the frame of `key`, if it has one.
    pub(crate) fn srcdoc_of(&self, key: FrameKey) -> Option<(FrameId, String)> {
        let host = self.page(key.page).map(|p| p.frames.clone())?;
        let frame = host.frame(key)?;
        let owner = frame.owner?;
        let dom = host.dom.borrow();
        if !dom.is_connected(owner).unwrap_or(false) {
            return None;
        }
        let html = dom.get_attribute(owner, "srcdoc").ok().flatten()?.to_owned();
        Some((frame.id, html))
    }
}

impl Browser {
    pub(crate) fn refresh_frame_settings(&self, page: PageId) {
        let Some(p) = self.page(page) else { return };
        let host = &p.frames;
        {
            let mut settings = host.settings.borrow_mut();
            settings.user_agent = p.user_agent_override.clone();
            settings.extra_headers = p.extra_http_headers.clone();
            settings.cache_disabled = p.cache_disabled;
            settings.bypass_service_worker = p.bypass_service_worker;
            settings.viewport = p.viewport.clone();
            settings.max_touch_points = p.max_touch_points;
            settings.window_hidden = p.window_hidden;
        }
        let settings = host.settings.borrow().clone();
        let bindings: Vec<_> = host.children.borrow().values().filter_map(|d| d.main_frame.page_dom.clone()).collect();
        for dom in bindings {
            let _ = dom.set_user_agent_override(settings.user_agent.clone());
            dom.set_extra_http_headers(settings.extra_headers.clone());
            dom.set_cache_disabled(settings.cache_disabled);
            dom.set_bypass_service_worker(settings.bypass_service_worker);
            dom.set_max_touch_points(settings.max_touch_points);
        }
    }
}

/// Runs the script of a `javascript:` URL in `scope`: its result when that is a string (which
/// becomes the navigated frame's document), else None. An exception is reported.
pub(crate) fn javascript_url_result(scope: &pyro_js::Scope<'_>, script: &str) -> Option<String> {
    match scope.eval(script, None, 1) {
        Ok(value) if value.is_string() => value.to_string().ok(),
        Ok(_) => None,
        Err(e) => {
            scope.report_exception(&e);
            None
        }
    }
}

#[cfg(test)]
mod sandbox_tests {
    use super::Sandbox;

    #[test]
    fn presentation_is_blocked_unless_allow_presentation() {
        assert!(!Sandbox::parse(None).presentation_blocked, "no sandbox attribute: nothing is blocked");
        assert!(Sandbox::parse(Some("allow-scripts")).presentation_blocked);
        assert!(Sandbox::parse(Some("")).presentation_blocked);
        assert!(!Sandbox::parse(Some("allow-scripts allow-presentation")).presentation_blocked);
        assert!(!Sandbox::parse(Some("ALLOW-PRESENTATION")).presentation_blocked);
    }

    #[test]
    fn presentation_bit_round_trips_and_csp_sandbox_blocks_it() {
        for flags in ["allow-scripts", "allow-scripts allow-presentation"] {
            let s = Sandbox::parse(Some(flags));
            assert_eq!(Sandbox::from_bits(s.to_bits()).presentation_blocked, s.presentation_blocked);
            assert!(Sandbox::from_bits(s.to_bits()) == s);
        }
        assert!(Sandbox::from_csp("default-src 'self'; sandbox").unwrap().presentation_blocked);
        assert!(!Sandbox::from_csp("sandbox allow-presentation").unwrap().presentation_blocked);
        assert!(Sandbox::from_csp("default-src 'self'").is_none());
    }

    #[test]
    fn a_csp_sandbox_directive_with_an_out_of_grammar_code_point_is_ignored_whole() {
        // Chrome ignores the first `sandbox` (U+00A1) and uses the second, which allows scripts.
        let second = Sandbox::from_csp("sandbox\u{a1}; sandbox allow-scripts").unwrap();
        assert!(!second.scripts_disabled);
        // The same directive alone leaves no sandbox at all.
        assert!(Sandbox::from_csp("sandbox allow-scripts\u{a1}").is_none());
        assert!(Sandbox::from_csp("sandbox\u{b}").is_none());
    }
}

#[cfg(test)]
mod frame_id_tests {
    use super::child_of_frame_id;

    #[test]
    fn child_frame_ids_spell_their_keys() {
        for key in [0u64, 1, 42, 0xDEAD_BEEF, u64::MAX] {
            assert_eq!(child_of_frame_id(&format!("{key:032X}")), Some(key));
        }
        assert_eq!(child_of_frame_id(&format!("{:032x}", 0xABu64)), None, "lowercase is not an id we made");
        assert_eq!(child_of_frame_id("2A"), None);
        assert_eq!(child_of_frame_id(&format!("{:032X}", u128::from(u64::MAX) + 1)), None);
    }
}

/// An HTML `<iframe>` whose `loading` attribute is in the Lazy state.
pub(crate) fn is_lazy_iframe(dom: &pyro_dom::Dom, node: NodeId) -> bool {
    dom.element(node).is_ok_and(|e| {
        e.is_html() && &*e.name.local == "iframe" && e.attr("loading").is_some_and(|l| l.eq_ignore_ascii_case("lazy"))
    })
}
