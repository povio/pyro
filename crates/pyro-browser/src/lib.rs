//! Browser/page orchestration on the browser thread.
//!
//! Ownership (see docs/ARCHITECTURE.md): this crate owns the Browser →
//! Page → Frame tree, navigation state machine, realms per (frame, world),
//! init-script injection, window timers, and the ordered [`PageEvent`] stream
//! consumed by the automation layer. Document loading uses `pyro-dom`/`pyro-net`;
//! `pyro-webapi` supplies bindings in the main and isolated document worlds.

mod bindings;
mod bounce;
pub mod clock;
mod coop_report;
mod ca_embedded;
mod csp_embedded;
mod focus;
mod frames;
mod images;
mod loader;
mod media;
mod nav;
mod network_idle;
mod preload;
mod prefetch;
mod prerender;
mod quiet;
mod refresh;
mod responsive_frames;
mod speculate;
mod speculation_document_rules;
mod speculation_rules;
mod speculation_tags;
mod stylesheets;
mod template_src;
mod viewport;
mod web_bundle;
mod window;

use pyro_js::{Engine, EngineHooks, JsError, Realm, RealmId, RealmOptions};
use pyro_runtime::{EventLoop, LoopHandle, LoopState, RunOutcome, Scheduler};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub use frames::{realm_page, FrameInfo};
pub use images::LazyStarted;
use frames::{FrameHost, FrameKey};
pub use loader::{
    FetchDone, FetchRequest, NetLoader, Purpose, Resource, ResourceCancellation, ResourceKind, ResourceLoader, StaticLoader,
};
pub use nav::{set_navigation_rate_limit, History, HistoryEntry, Location, PageNav, Performance};
pub use network_idle::NetworkIdle;
pub use prerender::PrerenderStats;
pub use quiet::{PageWork, WorkStamp, TIMER_HORIZON};
pub use window::{note_client_activity, request_native_frame, Window, WindowData};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId(pub u32);

/// A browser context (CDP `browserContextId`): pages sharing network state
/// (own `pyro_net::NetClient`, hence cookie jar). Context 0 is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContextId(pub u32);

pub const DEFAULT_CONTEXT: ContextId = ContextId(0);

/// Network settings a browser context has of its own instead of the
/// browser's ([`Browser::create_context_with`]).
#[derive(Debug, Clone, Default)]
pub struct ContextNet {
    /// Its proxy (`Some(None)`: none), `Target.createBrowserContext proxyServer`.
    pub proxy: Option<Option<pyro_net::ProxyConfig>>,
    /// The `User-Agent` of its requests and its pages' `navigator.userAgent`
    /// (a page's `Emulation.setUserAgentOverride` still takes its place).
    pub user_agent: Option<String>,
}

struct ContextState {
    id: ContextId,
    loader: Option<Rc<dyn ResourceLoader>>,
    net: Option<pyro_net::NetClient>,
    /// The bodies its pages' layouts loaded, shared with the contexts that
    /// go out with the same network identity ([`Browser::layout_bodies_for`]).
    layout_bodies: std::sync::Arc<pyro_dom::layout::SubresourceBodies>,
    local_storage: pyro_webapi::StorageNamespace,
    /// Permissions and clipboard its pages share.
    services: Rc<pyro_webapi::ContextServices>,
    init_scripts: Vec<InitScript>,
    /// URLs committed by frames in this context (for `:visited`).
    visited_urls: std::collections::HashSet<String>,
}

/// pyro: the client id of `frame`'s current document (`SubresourceOptions::client`).
pub fn document_client(frame: &Frame) -> String {
    format!("{}#{}", frame.id.0, frame.loader_id.0)
}

/// pyro: the layout body key of `request` as `frame`'s document sends it (the ONE place a page
/// writer's key is built: from the request actually sent, destination included): its default
/// referrer (the document's) and policy count as the defaults layout sends.
pub(crate) fn layout_key_of(frame: &Frame, request: &FetchRequest, integrity: Option<&str>) -> pyro_dom::layout::LayoutBodyKey {
    // (`integrity`: the integrity metadata the request was checked against, part of it.)
    let mut options = pyro_dom::layout::SubresourceOptions {
        crossorigin: request.crossorigin.clone(),
        integrity: integrity.map(str::to_owned),
        referrer: request.referrer.clone().filter(|r| *r != frame.base_url),
        referrer_policy: request.referrer_policy.map(|p| p.as_str().to_owned()),
    };
    let destination = match request.kind {
        ResourceKind::Stylesheet => pyro_dom::layout::SubresourceKind::Style,
        ResourceKind::Font => pyro_dom::layout::SubresourceKind::Font,
        ResourceKind::Fetch => pyro_dom::layout::SubresourceKind::Document,
        _ => {
            options.referrer.clone_from(&request.referrer);
            options.referrer_policy = Some(request.referrer_policy.or_else(|| frame.page_dom.as_ref().map(|dom| dom.referrer_policy())).unwrap_or_default().as_str().to_owned());
            pyro_dom::layout::SubresourceKind::Image
        }
    };
    pyro_dom::layout::LayoutBodyKey::new(&document_client(frame), &request.url, &options, destination)
}

/// pyro: what a capture knows of one document's images ([`Browser::document_images`]).
#[derive(Clone, Debug, Default)]
pub struct DocumentImages {
    /// The URLs of its list of available images.
    pub available: std::collections::HashSet<String>,
    /// The URLs its elements requested as images (`<img>`, SVG `<image>`, `<object>`).
    pub requested: std::collections::HashSet<String>,
    /// It had fired `load`.
    pub loaded: bool,
}

/// pyro: what a renderer's sub-resource request carries beyond its URL, as a CSS `url()`'s
/// request URL modifiers ask (CSS Values 5 § 4.5.4). The defaults are a sub-resource's: no-cors,
/// no integrity metadata, the document as referrer with its policy.
#[derive(Clone, Debug, Default)]
pub struct SubresourceOptions {
    /// `anonymous` or `use-credentials`: the request's mode is "cors", with those credentials.
    pub crossorigin: Option<String>,
    /// Integrity metadata: a response whose body matches none of it fails, as does a
    /// cross-origin one fetched without CORS.
    pub integrity: Option<String>,
    /// The request's referrer (the style sheet a `url()` was written in); `None`: the document.
    pub referrer: Option<String>,
    /// The request's referrer policy; `None`: the document's.
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// The document the request is made for, as `"<frame id>#<loader id>"` (`None`: the page's
    /// current document): the request is that frame's, with its origin (opaque in a sandboxed
    /// frame), and only while that document is the frame's (a request of a document since
    /// navigated away from is not sent).
    pub client: Option<String>,
}

fn subresource_request_with(
    frame: &Frame,
    page: PageId,
    url: String,
    kind: ResourceKind,
    options: &SubresourceOptions,
) -> FetchRequest {
    FetchRequest {
        csp: None,
        required_csp: None,
        required_connection_allowlist: None,
        initiator_origin: None,
        purpose: None,
        parser_priority: false,
        render_blocking: false,
        credentials: None,
        post: None,
        url,
        kind,
        page,
        referrer: Some(options.referrer.clone().unwrap_or_else(|| frame.base_url.clone())),
        referrer_policy: options.referrer_policy,
        frame_id: Some(frame.id.0.clone()),
        loader_id: Some(frame.loader_id.0.clone()),
        crossorigin: options.crossorigin.clone(),
        initiator: None,
        module: None,
        part: None,
        accept_signature: None,
            ch_width: None,
        integrity: options.integrity.clone(),
        initiator_url: None,
    }
}

/// CDP frame id (upstream uses a stable string per frame).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FrameId(pub String);

/// CDP loader id; changes for every cross-document navigation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LoaderId(pub String);

/// Why a navigation started (CDP `Page.frameRequestedNavigation.reason` subset,
/// mirroring upstream `Notification.zig`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationReason {
    AddressBar,
    Anchor,
    FormGet,
    FormPost,
    Script,
    History,
    InitialFrameNavigation,
}

/// How a navigation's commit changes the session history (HTML "history
/// handling"), decided by the navigation's intent rather than its URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryHandling {
    /// A new entry after the current one (a same-URL push replaces instead).
    Push,
    /// A new entry in place of the current one (`location.replace`).
    Replace,
    /// Traversal to the current index, set by `history.go()`: the entry keeps
    /// its id and state.
    Traverse,
    /// Reload of the current entry, which keeps its id and state.
    Reload,
}

/// The document a commit replaces, as far as freeing it goes
/// (`Browser::commit_document`).
#[derive(Clone, Copy)]
enum Replaced {
    /// None, or the initial about:blank one as it was made.
    Nothing,
    /// The initial about:blank one, given content since.
    FilledBlank,
    /// A loaded one.
    Loaded,
}

#[derive(Debug, Clone)]
pub struct NavigateOpts {
    /// Body and content type of a form POST (`None`: GET).
    pub post: Option<(Vec<u8>, String)>,
    pub url: String,
    pub reason: NavigationReason,
    /// CDP request id of `Page.navigate`, so the response can be ordered after
    /// `frameStartedLoading` and before lifecycle events.
    pub cdp_request_id: Option<u64>,
    pub referrer: Option<String>,
    /// The policy the request is sent with (its initiator's: a link's or
    /// frame's `referrerpolicy`, `rel=noreferrer`, the document that
    /// navigates another frame); `None`: the navigated frame's current
    /// document's.
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// The serialized origin ("null" when opaque) of the document that started the navigation: the
    /// incumbent document of a link, a form, `window.open`, a `location` setter or a meta refresh; the
    /// embedding document for a frame's `src`. `None` only for a navigation nobody's document started: the
    /// address bar, CDP, a history traversal (the user agent's own: a frame's is attributed to its parent
    /// by the loader), a document's initial `about:blank`, an `about:srcdoc` or `javascript:` result (no
    /// request). Device Bound Session Credentials decide on it who may make a session refresh.
    pub initiator_origin: Option<String>,
    /// `PageDom::id` of the DOCUMENT that started the navigation, where a document did and the
    /// caller knows which (a link, a form, a `location` setter or a meta refresh); `None` otherwise.
    /// A prerender's activation is claimed by the document that asked for it only, not by any
    /// document of its origin (`prerender::claim_prerender`).
    pub initiator_document: Option<u64>,
    /// The policy container of the document that started the navigation, snapshotted as it began and
    /// only for a navigation to a local-scheme URL (`about:blank`, `blob:`, `data:`): HTML "determining
    /// navigation params policy container" gives such a document its INITIATOR's CSP (and embedder
    /// policy), not its parent's or its creator's. `None`: no document started it (the address bar, a
    /// traversal, a frame's `src`, whose initiator is the embedder) or the URL is not local.
    pub initiator_csp: Option<std::sync::Arc<pyro_webapi::csp::InheritedCsp>>,
    /// The document base URL of the initiator (for `about:blank`) or parent (for `about:srcdoc`),
    /// snapshotted when the navigation starts or restored from history (`DocFacts::about_base_url`).
    pub initiator_base_url: Option<String>,
    /// Override for `Sec-Fetch-User`: whether the navigation was initiated with user activation
    /// (`None` falls back to the target document's pending/directive gesture).
    pub user_activated: Option<bool>,
}

/// [`NavigateOpts::initiator_csp`] of a navigation to `url` that `initiator`'s document starts: its
/// policy container when `url` is a local scheme (a copy: the policies the document has now), else
/// nothing, so a navigation to a network URL costs nothing.
pub(crate) fn initiator_csp(url: &str, initiator: &pyro_webapi::PageDom) -> Option<std::sync::Arc<pyro_webapi::csp::InheritedCsp>> {
    loader::is_local_scheme(url).then(|| std::sync::Arc::new(pyro_webapi::csp::InheritedCsp::of(initiator)))
}

impl NavigateOpts {
    pub fn address_bar(url: impl Into<String>) -> Self {
        NavigateOpts {
            post: None,
            url: url.into(),
            reason: NavigationReason::AddressBar,
            cdp_request_id: None,
            referrer: None,
            referrer_policy: None,
            initiator_origin: None,
            initiator_document: None,
            initiator_csp: None,
            initiator_base_url: None,
            user_activated: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameDocumentKind {
    Push,
    Replace,
    Fragment,
}

/// Ordered page lifecycle events (upstream `Notification` equivalents).
#[derive(Debug, Clone)]
pub enum PageEvent {
    FrameNavigate {
        frame_id: FrameId,
        loader_id: LoaderId,
        url: String,
        reason: NavigationReason,
        cdp_request_id: Option<u64>,
    },
    FrameNavigated {
        frame_id: FrameId,
        loader_id: LoaderId,
        url: String,
        reason: NavigationReason,
        cdp_request_id: Option<u64>,
        timestamp: f64,
        /// The committed document is the error document of a navigation
        /// to this URL ([`ERROR_DOCUMENT_URL`]; CDP `Frame.unreachableUrl`).
        unreachable_url: Option<String>,
    },
    FrameNavigatedWithinDocument {
        frame_id: FrameId,
        url: String,
        kind: SameDocumentKind,
    },
    FrameNavigateFailed {
        frame_id: FrameId,
        loader_id: LoaderId,
        url: String,
        error: String,
        cdp_request_id: Option<u64>,
        /// An error document for the failure commits next, under the same
        /// loader (`FrameNavigated` with `unreachable_url`): loading goes on.
        error_page: bool,
    },
    /// A realm became available for (frame, world); init scripts already ran.
    RealmCreated {
        frame_id: FrameId,
        realm: RealmId,
        world: Option<String>,
        origin: String,
    },
    RealmDestroyed {
        frame_id: FrameId,
        realm: RealmId,
    },
    FrameDomContentLoaded {
        frame_id: FrameId,
        loader_id: LoaderId,
        timestamp: f64,
    },
    FrameLoaded {
        frame_id: FrameId,
        loader_id: LoaderId,
        timestamp: f64,
    },
    FrameNetworkAlmostIdle {
        frame_id: FrameId,
        loader_id: LoaderId,
    },
    FrameNetworkIdle {
        frame_id: FrameId,
        loader_id: LoaderId,
    },
    FrameChildFrameCreated {
        parent: FrameId,
        frame_id: FrameId,
    },
    FrameChildFrameDetached {
        parent: FrameId,
        frame_id: FrameId,
    },
    FrameDestroyed {
        frame_id: FrameId,
    },
    JavascriptDialogOpening {
        frame_id: FrameId,
        kind: String,
        message: String,
        default_prompt: Option<String>,
    },
    /// The dialog [`PageEvent::JavascriptDialogOpening`] reported was
    /// dismissed (reported dialogs do not block; see
    /// [`PageObserver::javascript_dialog`]).
    JavascriptDialogClosed {
        frame_id: FrameId,
    },
    /// An `<input type=file>` was activated (no native picker opens).
    FileChooserOpened {
        frame_id: FrameId,
        input: pyro_dom::NodeId,
        multiple: bool,
    },
    /// A link or `window.open` targets a new browsing context: the embedder
    /// opens `url` in a new page of the same browser context (no engine page
    /// exists yet). `opener` is whether the popup keeps its opener; `ticket`
    /// is set for `window.open`, and the embedder holds it as long as the
    /// popup page lives.
    PopupRequested {
        frame_id: FrameId,
        url: String,
        opener: bool,
        ticket: Option<std::rc::Rc<pyro_webapi::PopupTicket>>,
        window_features: pyro_webapi::window_features::WindowFeatures,
        window_name: String,
        user_gesture: bool,
        referrer: Option<String>,
        referrer_policy: Option<pyro_net::ReferrerPolicy>,
        /// The serialized origin ("null" when opaque) of the document that called `window.open`.
        initiator_origin: String,
        /// The `PageDom::id` of the document that requested the popup (for `target_hint: "_blank"`
        /// prerender activation).
        initiator_document: Option<u64>,
        /// The popup sandboxing flag set the new window takes (`Sandbox::to_bits`, 0: none), a
        /// window with no opener (`noopener`, no ticket) included.
        sandbox_bits: u32,
    },
    /// The object `window.open` returned asked something of its popup. Comes
    /// after that popup's `PopupRequested`.
    PopupCommand {
        popup: std::rc::Rc<pyro_webapi::PopupState>,
        command: pyro_webapi::PopupCommand,
    },
    /// A popup page's own script called `window.close()`: the embedder
    /// closes the page. Only popups (pages adopted with [`Browser::adopt_popup`]
    /// and a ticket) are script-closable; other pages ignore the call.
    CloseRequested {
        frame_id: FrameId,
    },
    /// A native download was initiated, before its bytes finish fetching.
    DownloadStarted,
    /// A hyperlink download finished fetching (or failed).
    Download {
        frame_id: FrameId,
        url: String,
        suggested_filename: String,
        body: Result<bytes::Bytes, String>,
    },
}

/// Receives page events in emission order on the browser thread.
///
/// `FrameNavigatedWithinDocument` for `history.pushState`/`replaceState` and
/// fragment navigation is delivered synchronously from inside the JavaScript
/// call that caused it (as browsers do), so implementations must not run
/// JavaScript or re-enter the browser; queueing the event is the intent.
pub trait PageObserver {
    fn on_page_event(&self, page: PageId, event: &PageEvent);

    /// Transport progress of fetch/XHR or cached resource `request` became visible to
    /// the script of the document loaded by `loader`, before any script it
    /// causes runs (`pyro_webapi::PageHooks::network_delivery`). `frontier` is
    /// cumulative for the request. A zero frontier records the request announcement
    /// without publishing its response. Request ids are per browser context (each
    /// context has its own `pyro_net::NetClient`), so `context` is part of the
    /// identity; `loader` tells an old document's requests from its
    /// successor's. Called synchronously on the browser thread: implementations
    /// may only record or publish, never run script or re-enter the browser.
    fn on_network_delivery(
        &self,
        _page: PageId,
        _context: ContextId,
        _loader: &LoaderId,
        _request: pyro_net::RequestId,
        _frontier: pyro_net::NetworkDelivery,
    ) {
    }

    /// A document of `page` started or ended a dedicated worker. May be called
    /// with script on the stack or while the page is being disposed: only record.
    fn on_worker_event(&self, _page: PageId, _event: pyro_webapi::WorkerEvent) {}

    /// Page JavaScript in frame `frame` (document `url`) opened an `alert`,
    /// `confirm` or `prompt` dialog (`kind`). Called synchronously with the
    /// script on the stack, so like the other callbacks it must not run
    /// script or re-enter the browser. An embedder that shows the dialog
    /// (CDP with a session that has Page enabled) waits for its answer here
    /// and returns it: the script stays suspended meanwhile. `None` (the
    /// default) reports the dialog as [`PageEvent::JavascriptDialogOpening`]
    /// and the call returns what a dismissed dialog gives.
    fn javascript_dialog(
        &self,
        _page: PageId,
        _frame: &FrameId,
        _url: &str,
        _kind: &str,
        _message: &str,
        _default_prompt: Option<&str>,
    ) -> Option<pyro_webapi::DialogAnswer> {
        None
    }
}

pub(crate) type ObserverCell = Rc<RefCell<Option<Rc<dyn PageObserver>>>>;

/// Delivers `event` without holding the cell borrow during the callback.
pub(crate) fn emit_to(cell: &ObserverCell, page: PageId, event: &PageEvent) {
    let observer = cell.borrow().clone();
    if let Some(o) = observer {
        // A prerender nobody activated yet is silent.
        let page = reported_page(cell, page);
        if page != prerender::SILENT_PAGE {
            o.on_page_event(page, event);
        }
    }
}

thread_local! {
    /// The page ids a prerender's documents keep after its activation (`prerender.rs`): the
    /// documents of the prerendered page were made as page `P` and every task and closure of theirs
    /// names `P`, while the embedder knows the tab they were activated in as `E`. Entries are
    /// `(observer cell, P, E)`: keyed by the browser's observer cell (its identity) so that two
    /// browsers of a thread never share one. Empty unless a prerender was activated.
    static REPORTED: RefCell<Vec<(usize, PageId, PageId)>> = const { RefCell::new(Vec::new()) };
}

fn cell_key(cell: &ObserverCell) -> usize {
    Rc::as_ptr(cell) as *const () as usize
}

/// The page id the embedder knows `page` by: the tab a prerendered page was activated in, else
/// `page` itself (one thread-local read of an empty list for a browser that never activated one).
pub(crate) fn reported_page(cell: &ObserverCell, page: PageId) -> PageId {
    // (`try_with`: a browser dropped while its thread's locals are being destroyed has no routes.)
    REPORTED
        .try_with(|r| {
            let r = r.borrow();
            if r.is_empty() {
                return page;
            }
            let key = cell_key(cell);
            r.iter().find(|(c, from, _)| *c == key && *from == page).map_or(page, |(_, _, to)| *to)
        })
        .unwrap_or(page)
}

/// From now on `page`'s events reach the embedder as `tab`'s (`prerender::SILENT_PAGE`: not at all).
pub(crate) fn report_as(cell: &ObserverCell, page: PageId, tab: PageId) {
    let key = cell_key(cell);
    let _ = REPORTED.try_with(|r| {
        let mut r = r.borrow_mut();
        r.retain(|(c, from, _)| !(*c == key && *from == page));
        r.push((key, page, tab));
    });
}

pub(crate) fn forget_reported_page(cell: &ObserverCell, page: PageId) {
    let key = cell_key(cell);
    let _ = REPORTED.try_with(|r| r.borrow_mut().retain(|(c, from, _)| !(*c == key && *from == page)));
}

fn forget_reported(cell: &ObserverCell) {
    let key = cell_key(cell);
    let _ = REPORTED.try_with(|r| r.borrow_mut().retain(|(c, ..)| *c != key));
}

/// Script evaluated in every new document before page scripts
/// (`Page.addScriptToEvaluateOnNewDocument`).
/// A global function reporting its calls to the engine hooks (CDP
/// `Runtime.addBinding`), defined in every new realm of a page before its
/// init scripts run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub name: String,
    /// `None`: every world; `Some(name)`: realms of that world ("" is the
    /// main world).
    pub world: Option<String>,
}

impl Binding {
    pub(crate) fn applies_to(&self, world: Option<&str>) -> bool {
        self.world.as_deref().is_none_or(|w| w == world.unwrap_or(""))
    }
}

#[derive(Debug, Clone)]
pub struct InitScript {
    pub id: String,
    pub source: String,
    /// `None` = main world; `Some(name)` = isolated world created on demand.
    pub world: Option<String>,
}

#[derive(Clone)]
pub struct FrameRealm {
    pub world: Option<String>,
    pub realm: Realm,
}

#[derive(Clone)]
pub struct Frame {
    pub id: FrameId,
    pub parent: Option<FrameId>,
    pub(crate) parent_key: Option<frames::FrameKey>,
    pub owner: Option<pyro_dom::NodeId>,
    pub name: String,
    pub(crate) names_by_origin: std::collections::HashMap<String, String>,
    pub base_url: String,
    pub(crate) sandbox: frames::Sandbox,
    /// The container's policy for `fullscreen` when the frame's navigation began (HTML takes the
    /// container policy then; a later attribute change applies to the next navigation):
    /// whether it had `allowfullscreen`, and its `allow` attribute. Top-level frames: none.
    pub(crate) fullscreen_container: frames::FullscreenContainer,
    pub url: String,
    pub loader_id: LoaderId,
    pub realms: Vec<FrameRealm>,
    /// DOM store of the page (shared by its documents) and this frame's document.
    pub dom: Option<pyro_dom::parse::DomRef>,
    pub document: Option<pyro_dom::NodeId>,
    /// Binding state shared by this document's main and isolated worlds.
    pub page_dom: Option<Rc<pyro_webapi::PageDom>>,
    /// Network quiet milestones the current document has reported.
    pub network_idle: NetworkIdle,
    pub origin: String,
    pub(crate) opaque_origin: u64,
    pub dom_content_loaded: bool,
    pub loaded: bool,
    /// The frame shows the error document of a navigation that failed
    /// ([`ERROR_DOCUMENT_URL`]): the URL it could not reach, and why.
    pub unreachable: Option<NavigationError>,
}

/// URL of the document a new window shows when its navigation fails on the
/// network, as in Chrome (its `Frame.unreachableUrl` is the URL that failed).
pub const ERROR_DOCUMENT_URL: &str = "chrome-error://chromewebdata/";

/// A navigation that failed with a network error, which a frame's error
/// document stands for ([`Frame::unreachable`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationError {
    /// The URL the navigation could not reach.
    pub url: String,
    /// The network error (`net::ERR_CONNECTION_REFUSED`, ...).
    pub error: String,
}

impl Frame {
    /// The document providing the navigation's client referrer; a srcdoc
    /// document obtains it from its nearest non-srcdoc container document.
    pub(crate) fn navigation_referrer(&self) -> Option<String> {
        self.page_dom.as_ref()?.client_referrer().map(Into::into)
    }

    /// Field-wise equality by identity (realm ids, shared `Rc`s), without cloning.
    pub(crate) fn same_as(&self, other: &Frame) -> bool {
        self.id == other.id
            && self.parent == other.parent
            && self.owner == other.owner
            && self.name == other.name
            && self.base_url == other.base_url
            && self.sandbox == other.sandbox
            && self.fullscreen_container == other.fullscreen_container
            && self.url == other.url
            && self.loader_id == other.loader_id
            && self.realms.len() == other.realms.len()
            && self.realms.iter().zip(&other.realms).all(|(a, b)| a.world == b.world && a.realm.id() == b.realm.id())
            && match (&self.dom, &other.dom) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.document == other.document
            && match (&self.page_dom, &other.page_dom) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.network_idle == other.network_idle
            && self.origin == other.origin
            && self.opaque_origin == other.opaque_origin
            && self.dom_content_loaded == other.dom_content_loaded
            && self.unreachable == other.unreachable
            && self.loaded == other.loaded
    }
    pub fn main_realm(&self) -> Option<&Realm> {
        self.realms.iter().find(|r| r.world.is_none()).map(|r| &r.realm)
    }

    pub fn world(&self, name: &str) -> Option<&Realm> {
        self.realms.iter().find(|r| r.world.as_deref() == Some(name)).map(|r| &r.realm)
    }
}

/// Document state is shared by the main-frame and child-frame loading paths.
pub struct DocumentState {
    pub main_frame: Frame,
    pub nav: Rc<PageNav>,
    pub(crate) pending_loader: Option<LoaderId>,
    /// Container attribute processing queued before its navigation has a loader.
    pub(crate) pending_frame_attributes: usize,
    /// Current/pending navigation was deferred as `loading="lazy"`, so it does
    /// not delay the parent document's `load` event.
    pub(crate) lazy_navigation: bool,
    /// A superseded initial child navigation unblocked the parent's `load` event
    /// while a replacement navigation is still pending in the child.
    pub(crate) unblocked_parent_load: bool,
    pub(crate) pending_cancel: Option<ResourceCancellation>,
    /// The loader and URL of `pending_loader` when the frame's scripts
    /// started it, which `document.open()` stops (HTML "stop loading").
    pub(crate) pending_script: Option<(LoaderId, String)>,
    /// The loader of `pending_loader` when it is a planned form navigation
    /// of this frame: a history traversal to another document queued before
    /// it committed does not take its place (Chrome: `f.submit();
    /// history.back()` submits, as `history.back(); f.submit()` does).
    pub(crate) pending_planned: Option<LoaderId>,
    /// Loader id whose POST body was rewritten to GET by a 301/302/303 redirect.
    pub(crate) pending_post_dropped: Option<LoaderId>,
    pub(crate) load: Option<loader::DocumentLoad>,
    /// HTML "list of scripts that will execute in order as soon as possible".
    pub(crate) in_order_scripts: loader::InOrderScripts,
    /// Deferred scripts written via `document.write()` before `document.close()`.
    pub(crate) written_deferred: std::collections::VecDeque<Rc<RefCell<loader::PendingScript>>>,
    /// Whether `document.close()` has finished the current script-created parser.
    pub(crate) written_closed: bool,
    pub(crate) stylesheets: stylesheets::Stylesheets,
    pub(crate) images: images::Images,
    pub(crate) preloads: preload::Preloads,
    /// The speculation rule sets registered by this document (`speculation_rules`).
    pub(crate) speculation: speculation_rules::SpeculationRules,
    pub(crate) refresh: refresh::Refresh,
    pub(crate) _owner_pin: Option<loader::ResourceNode>,
    /// CSP Embedded Enforcement: the policy the current document's navigation required (the
    /// snapshot its frame's navigation took, whether the document was fetched, made locally
    /// (about:blank, about:srcdoc) or is the error document of a blocked response), which bounds
    /// what its own child frames may require (`csp_embedded::requirement`).
    pub(crate) required_csp: Option<String>,
    /// The required policy of the navigation about to commit, which `commit_document` takes as
    /// it starts (so a commit that fails cannot leave it for a later one) and gives the committed
    /// document as `required_csp`. A commit that set none (a top-level document's) leaves none.
    pub(crate) committing_required_csp: Option<String>,
    /// The sandboxing flags of the enforced `Content-Security-Policy` `sandbox` directive of
    /// the response about to commit, which `commit_document` takes: they are part of the
    /// document's sandboxing flag set when its origin is decided (HTML "determining the origin"),
    /// so without `allow-same-origin` it is opaque and the initial about:blank Window is not
    /// reused.
    pub(crate) committing_csp_sandbox: Option<frames::Sandbox>,
    /// True when the navigation about to commit renders an inline plugin document (e.g. PDF)
    /// that must have an opaque origin per HTML § 7.6.8 without inheriting sandbox flags.
    pub(crate) committing_opaque_plugin: bool,
    /// Container `sandbox` attribute snapshotted when the committing iframe navigation began
    /// (HTML "beginning navigation": mutating `iframe.sandbox` while a load is in flight does not
    /// retroactively alter that load's sandboxing flags).
    pub(crate) committing_sandbox: Option<frames::Sandbox>,
    /// The CSP `sandbox` flags of the active document's enforced policies (a `javascript:`
    /// result that replaces it keeps them).
    pub(crate) csp_sandbox: Option<frames::Sandbox>,
    /// The required policy the document about to commit accepted (a local scheme,
    /// `Allow-CSP-From`) and enforces besides its own, which `begin_document` takes as it starts
    /// and appends to the document's CSP list before its parser runs
    /// (`csp_embedded::enforce_on_document`).
    pub(crate) enforce_required_csp: Option<String>,
    /// Document Policy: effective required document policy passed down to child frames (`Require-Document-Policy`
    /// merged with ancestor `policy` requirements).
    pub(crate) required_document_policy: Option<String>,
    pub(crate) committing_required_document_policy: Option<String>,
    pub(crate) nav_required_document_policy: Option<String>,
}

impl DocumentState {
    /// The loader of a navigation whose document is still being fetched
    /// (not committed yet): the frame still shows the previous document.
    pub fn pending_loader(&self) -> Option<&LoaderId> {
        self.pending_loader.as_ref()
    }
}

pub struct Page {
    pub id: PageId,
    /// Set by every mutable access; `sync_root` compares only when set.
    pub(crate) root_dirty: Cell<bool>,
    pub context: ContextId,
    pub init_scripts: Vec<InitScript>,
    /// `Runtime.addBinding` functions, kept across navigation.
    pub bindings: Vec<Binding>,
    document: DocumentState,
    pub(crate) frames: Rc<FrameHost>,
    session_storage: pyro_webapi::StorageNamespace,
    /// Set for a `window.open` popup: the opener's object reaches this
    /// page's documents through it, and dropping it tells the opener the
    /// popup closed.
    pub(crate) popup: Option<Rc<pyro_webapi::PopupTicket>>,
    pub(crate) script_closable: bool,
    /// A popup's about:blank documents take the opener's origin and base
    /// URL (origin, opaque-origin token, base URL), as a child frame's do
    /// from its parent.
    opener_origin: Option<(String, u64, String)>,
    /// The page whose `window.open` made this popup, also when it has no opener handle
    /// (`noopener`): the page whose speculation-rules prefetches its first navigations may use.
    popup_creator: Option<PageId>,
    /// A popup's sandboxing flags from the sandboxed document that opened it (HTML "popup
    /// sandboxing flag set"): its top-level documents take them.
    popup_sandbox: Option<frames::Sandbox>,
    /// Embedded credentials `(origin, username, password)` of the top-level document's navigation URL,
    /// used to allow same-origin subresources carrying matching credentials (Fetch embedded credentials).
    top_credentials: Option<(url::Origin, String, Option<String>)>,
    user_agent_override: Option<pyro_webapi::UserAgentOverride>,
    /// `navigator.maxTouchPoints` of its documents (touch emulation).
    max_touch_points: u32,
    /// The page's window is minimized (`Browser.setWindowBounds`): its documents, current and future, are hidden.
    window_hidden: bool,
    /// `Emulation.setScriptExecutionDisabled`: documents committed from now
    /// on, and their frames, run no script of their own.
    script_execution_disabled: bool,
    /// `Page.setBypassCSP`: documents committed from now on, in all its
    /// frames, take no Content-Security-Policy.
    bypass_csp: bool,
    extra_http_headers: pyro_net::http::HeaderMap,
    cache_disabled: bool,
    bypass_service_worker: bool,
    request_defaults: pyro_net::RequestDefaults,
    viewport: pyro_dom::media::Viewport,
    /// Unemulated viewport selected when this desktop window was created.
    native_viewport: pyro_dom::media::Viewport,
    pending_resize: Option<LoaderId>,
    /// Set for a speculation-rules prerender that has not been activated: the page is hidden
    /// from the embedder (never registered with it), its documents are prerendering
    /// (`document.prerendering`), and the entry says whose it is (`prerender.rs`).
    pub(crate) prerender: Option<prerender::PrerenderTag>,
    /// Live top-level documents parked in the back/forward cache, keyed by `PageNav` `doc_seq`.
    bfcache: Vec<BfCacheEntry>,
    /// `NotRestoredReasons` recorded when leaving a non-BFCache-eligible history entry, keyed by
    /// `PageNav` `doc_seq`, delivered to the document when traversing back to it.
    not_restored: std::collections::HashMap<u64, pyro_webapi::performance::NotRestoredReasons>,
}

struct BfCacheEntry {
    doc_seq: u64,
    url: String,
    partition_site: Option<String>,
    parked_at: std::time::Instant,
    base_url: String,
    origin: String,
    opaque_origin: u64,
    loader_id: LoaderId,
    sandbox: frames::Sandbox,
    dom_content_loaded: bool,
    loaded: bool,
    realms: Vec<FrameRealm>,
    page_dom: Rc<pyro_webapi::PageDom>,
    dom: Rc<RefCell<pyro_dom::Dom>>,
    document: pyro_dom::NodeId,
    stylesheets: stylesheets::Stylesheets,
    images: images::Images,
    preloads: preload::Preloads,
    speculation: speculation_rules::SpeculationRules,
    refresh: refresh::Refresh,
    required_csp: Option<String>,
    required_document_policy: Option<String>,
    csp_sandbox: Option<frames::Sandbox>,
    nav_hooks: Vec<(pyro_js::RealmId, pyro_js::WeakRealm, Rc<pyro_js::Persistent>)>,
    nav_modules: Vec<(pyro_js::RealmId, Rc<pyro_js::Persistent>)>,
    children: std::collections::BTreeMap<u64, DocumentState>,
}

fn dispose_bfcache_entry(entry: BfCacheEntry) {
    entry.page_dom.dispose();
    let _ = entry.dom.borrow_mut().set_document_active(entry.document, false);
    for r in &entry.realms {
        window::cancel_timers(&r.realm);
        pyro_webapi::lifecycle::realm_disposed(&entry.page_dom, r.realm.id());
        r.realm.dispose();
    }
    for (_, child) in entry.children {
        if let Some(cd) = &child.main_frame.page_dom {
            cd.dispose();
            let _ = cd.dom.borrow_mut().set_document_active(cd.document(), false);
        }
        for r in &child.main_frame.realms {
            window::cancel_timers(&r.realm);
            if let Some(cd) = &child.main_frame.page_dom {
                pyro_webapi::lifecycle::realm_disposed(cd, r.realm.id());
            }
            r.realm.dispose();
        }
    }
}

impl std::ops::Deref for Page {
    type Target = DocumentState;
    fn deref(&self) -> &DocumentState {
        &self.document
    }
}
impl std::ops::DerefMut for Page {
    fn deref_mut(&mut self) -> &mut DocumentState {
        &mut self.document
    }
}

impl Page {
    /// pyro: the content sizes of the responsively embedded documents its iframes show (css-sizing-4
    /// responsive iframes: a `<meta name="responsive-embedded-sizing">` before the body), handed to the
    /// render snapshot (`Dom::set_frame_content_size`): an iframe of `frame-sizing: content-height` is
    /// as tall as its document's content. Each document updates its own iframes
    /// (`PageDom::sync_responsive_frames`, which script reads of its layout run too). Call before
    /// taking a render snapshot.
    pub fn update_responsive_frames(&self) {
        if !self.frames.has_children() {
            return;
        }
        // Innermost documents first: a responsively embedded document's own frames size it.
        let depth = |mut key: frames::FrameKey| {
            let mut depth = 0;
            while key.child.is_some() && depth < 64 {
                key = self.frames.parent_key(key);
                depth += 1;
            }
            depth
        };
        let mut keys: Vec<(usize, frames::FrameKey)> = self.frames.keys().into_iter().map(|k| (depth(k), k)).collect();
        keys.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, key) in keys {
            if let Some(page_dom) = self.frames.page_dom(key) {
                page_dom.sync_responsive_frames();
            }
        }
    }

    /// Gives each iframe of the page the document it shows as the renderer paints it (its render
    /// HTML, URL and scroll position; see [`pyro_dom::FrameDocument`]), innermost frames first so a
    /// frame's HTML holds its own frames' documents. pyro: each frame document carries its own
    /// sheets ([`pyro_dom::FrameDocument::sheets`]), never merged with the page's by URL.
    pub fn update_frame_documents(&self) -> Vec<pyro_dom::geometry::TransitionFrame> {
        update_frame_documents_of(&self.frames, self.main_frame.page_dom.as_ref(), None)
    }

    pub fn has_child_frames(&self) -> bool {
        self.frames.has_children()
    }

    /// Returns `(frame_client, page_dom)` for all child frames with an active layout worklet.
    pub fn layout_worklet_frames(&self) -> Vec<(String, Rc<pyro_webapi::PageDom>)> {
        self.frames
            .keys()
            .into_iter()
            .filter(|k| k.child.is_some())
            .filter_map(|k| {
                self.frames.with_frame(k, |f| {
                    let pd = f.page_dom.clone()?;
                    pd.has_layout_worklet().then(|| (document_client(f), pd))
                })?
            })
            .collect()
    }

    /// Copies the page's own request options (extra headers, cache bypass)
    /// into `defaults`, e.g. those derived from a user agent override.
    fn apply_request_options(&self, defaults: &mut pyro_net::RequestDefaults) {
        defaults.extra_headers = self.extra_http_headers.clone();
        defaults.cache_disabled = self.cache_disabled;
    }
}

/// The documents of a page's frames (`frames`'s store may hold other pages' too; `main`: the page's
/// top document).
fn frame_tree_documents_of(frames: &frames::FrameHost, main: Option<&Rc<pyro_webapi::PageDom>>) -> Vec<pyro_dom::NodeId> {
    let mut docs: Vec<pyro_dom::NodeId> =
        frames.keys().into_iter().filter_map(|k| frames.with_frame(k, |f| f.document).flatten()).collect();
    if let Some(d) = main.map(|p| p.document()) {
        if !docs.contains(&d) {
            docs.push(d);
        }
    }
    docs
}

/// [`Page::update_frame_documents`] for the frames of `frames` (a page's), whose top document is
/// `main`: also what a `drawElementImage` of an element holding a frame asks of its document's hooks
/// (`PageHooks::refresh_frame_documents`), as a screenshot does before its snapshot.
///
/// `only`: render just these frames and leave the documents the others have as they are (a
/// `drawElementImage`'s refresh, [`update_same_origin_frame_documents_of`]); `None`: all of them.
pub(crate) fn update_frame_documents_of(frames: &frames::FrameHost, main: Option<&Rc<pyro_webapi::PageDom>>, only: Option<&[frames::FrameKey]>) -> Vec<pyro_dom::geometry::TransitionFrame> {
    let mut transitions = Vec::new();
    if !frames.has_children() {
        if only.is_some() {
            return transitions;
        }
        if let Some(page_dom) = main {
            if let Ok(mut dom) = page_dom.dom.try_borrow_mut() {
                dom.set_frame_documents(&frame_tree_documents_of(frames, main), Vec::new());
                dom.frame_animations.clear();
                dom.frame_video_cues.clear();
            }
        }
        return transitions;
    }
    let depth = |mut key: frames::FrameKey| {
        let mut depth = 0;
        while key.child.is_some() && depth < 64 {
            key = frames.parent_key(key);
            depth += 1;
        }
        depth
    };
    let mut keys: Vec<(usize, frames::FrameKey)> =
        frames.keys().into_iter().filter(|k| k.child.is_some()).map(|k| (depth(k), k)).collect();
    keys.sort_by(|a, b| b.0.cmp(&a.0));
    let mut updated_frames: rustc_hash::FxHashSet<frames::FrameKey> = Default::default();
    let mut current_owners: Vec<pyro_dom::NodeId> = Vec::with_capacity(keys.len());
    // Deferred per-frame metadata for animations/cues (cheap Arc/Vec clones) and only clone
    // cached `FrameDocument`s if we actually need a full `dom.set_frame_documents` sync.
    let mut synced_entries: Vec<(pyro_dom::NodeId, frames::FrameKey, Option<pyro_dom::FrameDocument>)> =
        Vec::with_capacity(keys.len());
    let mut frame_animations = Vec::new();
    let mut frame_video_cues = Vec::new();
    for (_, key) in keys {
        if only.is_some_and(|only| !only.contains(&key)) {
            continue;
        }
        let Some((owner, page_dom, base_url, url, client)) = frames.with_frame(key, |f| {
            (f.owner, f.page_dom.clone(), f.base_url.clone(), f.url.clone(), document_client(f))
        })
        else {
            continue;
        };
        let (Some(owner), Some(page_dom)) = (owner, page_dom) else { continue };
        current_owners.push(owner);
        // Each frame's HTML is taken after its own frames' documents are set (deeper first).
        // (Its animated elements keyed, its animations kept for the renderer.)
        // pyro: at the frame document's own base (its `<base href>`), as the top document's
        // capture takes it (`render_base_url`).
        let frame_base = if base_url.is_empty() { &url } else { &base_url };
        let base = page_dom.render_base_url(frame_base);
        // pyro: with its own frames' table (set before, deeper first), which its markup names.
        let table = page_dom.dom.try_borrow().map(|dom| dom.frame_table(page_dom.document())).unwrap_or_default();
        let start = transitions.len();
        page_dom.transition_frames(&table.nonce, &mut transitions);
        let child_updated = !updated_frames.is_empty() && frames.child_keys(key).iter().any(|c| updated_frames.contains(c));
        let stamp = if transitions[start..].is_empty() && !child_updated {
            page_dom.try_layout().zip(page_dom.dom.try_borrow().ok()).map(|(l, dom)| l.observation_stamp(&dom))
        } else {
            None
        };
        let cache_hit = stamp.and_then(|stamp| {
            let cache = frames.snapshot_cache.borrow();
            let entry = cache.get(&key)?;
            (entry.stamp == stamp && entry.client == client && entry.base == base && entry.url == url)
                .then(|| (entry.document.client.clone(), entry.animations.clone(), entry.cues.clone()))
        });
        if let Some((doc_client, animations, cues)) = cache_hit {
            if !cues.is_empty() {
                frame_video_cues.push((doc_client.clone(), cues));
            }
            if let Some(animations) = animations {
                frame_animations.push((doc_client, animations));
            }
            synced_entries.push((owner, key, None));
        } else {
            updated_frames.insert(key);
            let (snapshot, animations, cues) = page_dom.render_snapshot_frame(&base, &transitions[start..]);
            let document = pyro_dom::FrameDocument {
                html: snapshot.html,
                document_url: (url != base).then_some(url.clone()),
                url: base.clone(),
                scroll: (snapshot.scroll_x, snapshot.scroll_y),
                client: client.clone(),
                frames: table,
                // pyro: its own sheets, with it (never merged into the page's by URL).
                sheets: snapshot.sheets.into_iter().collect(),
                highlights: snapshot.frame_highlights,
                vertical_scroll_disabled: snapshot.vertical_scroll_disabled,
                xml_document: snapshot.xml_document,
            };
            if let Ok(mut dom) = page_dom.dom.try_borrow_mut() {
                dom.set_frame_document(owner, Some(document.clone()));
            }
            let animations = animations.map(std::sync::Arc::new);
            let doc_client = document.client.clone();
            if let Some(stamp) = stamp {
                frames.snapshot_cache.borrow_mut().insert(
                    key,
                    frames::CachedFrameSnapshot {
                        stamp,
                        client,
                        base,
                        url,
                        document,
                        animations: animations.clone(),
                        cues: cues.clone(),
                    },
                );
                synced_entries.push((owner, key, None));
            } else {
                synced_entries.push((owner, key, Some(document)));
            }
            if !cues.is_empty() {
                frame_video_cues.push((doc_client.clone(), cues));
            }
            if let Some(animations) = animations {
                frame_animations.push((doc_client, animations));
            }
        }
    }
    let main_doc_id = main.map(|p| p.document());
    let store = main.map(|p| p.dom.clone());
    if let Some(store) = store {
        if only.is_some() {
            *frames.last_frame_docs_sync.borrow_mut() = None;
            if let Ok(mut dom) = store.try_borrow_mut() {
                // (Each frame's document is set above; those of the frames left out stay.)
                dom.frame_animations = frame_animations.into_iter().collect();
                dom.frame_video_cues = frame_video_cues.into_iter().collect();
            }
            return transitions;
        }
        let owners_unchanged = main_doc_id.is_some_and(|md| {
            frames
                .last_frame_docs_sync
                .borrow()
                .as_ref()
                .is_some_and(|(prev_md, prev_owners)| *prev_md == md && *prev_owners == current_owners)
        });
        if owners_unchanged && updated_frames.is_empty() {
            return transitions;
        }
        if let Ok(mut dom) = store.try_borrow_mut() {
            if !owners_unchanged {
                let cache = frames.snapshot_cache.borrow();
                let mut documents = Vec::with_capacity(synced_entries.len());
                for (owner, key, uncached) in synced_entries {
                    if let Some(doc) = uncached {
                        documents.push((owner, doc));
                    } else if let Some(entry) = cache.get(&key) {
                        documents.push((owner, entry.document.clone()));
                    }
                }
                drop(cache);
                dom.set_frame_documents(&frame_tree_documents_of(frames, main), documents);
                if let Some(md) = main_doc_id {
                    *frames.last_frame_docs_sync.borrow_mut() = Some((md, current_owners));
                }
            }
            dom.frame_animations = frame_animations.into_iter().collect();
            dom.frame_video_cues = frame_video_cues.into_iter().collect();
        }
    }
    transitions
}

/// [`update_frame_documents_of`] for a `drawElementImage` of an element of the document `drawing`
/// holding the frame elements `owners`: only the frames of `drawing`'s origin that those elements
/// hold, and the frames of that origin inside them. A frame of another origin (or an opaque one)
/// is not painted into a canvas a page can read back, and rendering it anyway would make the time
/// the call takes show what the frame holds; frames outside the drawn subtree are not painted
/// either.
pub(crate) fn update_same_origin_frame_documents_of(
    frames: &frames::FrameHost,
    main: Option<&Rc<pyro_webapi::PageDom>>,
    drawing: frames::FrameKey,
    owners: &[pyro_dom::NodeId],
) -> Vec<pyro_dom::geometry::TransitionFrame> {
    let Some(origin) = frames.with_frame(drawing, |f| f.origin.clone()).filter(|origin| origin != "null") else {
        return Vec::new();
    };
    let mut selected: Vec<frames::FrameKey> = Vec::new();
    let mut stack = vec![(drawing, true)];
    while let Some((parent, in_drawing)) = stack.pop() {
        for child in frames.child_keys(parent) {
            let Some((owner, child_origin)) = frames.with_frame(child, |f| (f.owner, f.origin.clone())) else { continue };
            // (The top frames must be held by the drawn subtree; the frames inside a selected one
            // are all painted with it.)
            if child_origin != origin || (in_drawing && !owner.is_some_and(|owner| owners.contains(&owner))) || selected.contains(&child) {
                continue;
            }
            selected.push(child);
            stack.push((child, false));
        }
    }
    if selected.is_empty() {
        return Vec::new();
    }
    update_frame_documents_of(frames, main, Some(&selected))
}

/// [`update_frame_documents_of`] for all descendant frames of `root` (including cross-origin
/// ones), used before a compositor-side view-transition old-state capture.
pub(crate) fn update_descendant_frame_documents_of(
    frames: &frames::FrameHost,
    main: Option<&Rc<pyro_webapi::PageDom>>,
    root: frames::FrameKey,
) -> Vec<pyro_dom::geometry::TransitionFrame> {
    let mut selected: Vec<frames::FrameKey> = Vec::new();
    let mut stack = vec![root];
    while let Some(parent) = stack.pop() {
        for child in frames.child_keys(parent) {
            if !selected.contains(&child) {
                selected.push(child);
                stack.push(child);
            }
        }
    }
    if selected.is_empty() {
        return Vec::new();
    }
    update_frame_documents_of(frames, main, Some(&selected))
}

/// Browser-thread state: the loop state type for [`EventLoop`].
pub struct Browser {
    /// Dropped (or handed to [`BrowserThread::return_engine`]'s slot) by
    /// this struct's `Drop`, before every other field as when it was a plain
    /// first field.
    pub engine: std::mem::ManuallyDrop<Engine>,
    /// Where the engine goes when this browser is dropped, instead of being
    /// dropped with it.
    engine_return: Option<EngineSlot>,
    sched: Scheduler<Browser>,
    pub pages: Vec<Page>,
    /// Shared with every page's [`PageNav`], which reports same-document
    /// commits synchronously (see [`PageObserver`]).
    observer: ObserverCell,
    next_id: Rc<Cell<u64>>,
    started: Instant,
    /// pyro: the layout body stores of this browser's network identities (`layout_bodies_for`):
    /// this browser's own, never shared with another browser of the process, whose document ids
    /// (frame and loader counters) may be the same.
    layout_stores: Vec<((Option<pyro_net::ProxyConfig>, String), std::sync::Arc<pyro_dom::layout::SubresourceBodies>)>,
    /// Finalized-wrapper payloads released at checkpoints (diagnostics).
    pub released_payloads: RefCell<u64>,
    /// Cross-thread handle to this browser's own loop (network completions).
    handle: LoopHandle<Browser>,
    /// Loader for contexts without their own (tests, about:blank-only setups).
    pub(crate) loader: Option<Rc<dyn ResourceLoader>>,
    contexts: Vec<ContextState>,
    /// When set, every new context gets its own NetClient with this config.
    net_config: Option<pyro_net::NetConfig>,
    /// `Security.setIgnoreCertificateErrors` sent browser-wide: applies to
    /// contexts created later too.
    ignore_certificate_errors: bool,
    /// Entries every context's local storage starts with.
    local_storage_seed: pyro_webapi::StorageSeed,
    /// Completions of in-flight fetches, keyed by completion id.
    pub(crate) completions: std::collections::HashMap<u64, FetchDone>,
    /// Fetch id of a streaming HTML document currently being delivered via `fetch_ready`.
    pub(crate) delivering_stream_id: Option<u64>,
    /// Active streaming HTML document loads, mapping fetch completion id to its frame.
    pub(crate) streaming_docs: std::collections::HashMap<u64, FrameKey>,
    pub(crate) streaming_templates: std::collections::HashMap<u64, template_src::TemplateStream>,
    pub(crate) template_fetches: std::collections::HashMap<pyro_dom::NodeId, (LoaderId, String)>,
    ready_responses: loader::ReadyResponses,
    /// The speculation-rules prefetches of this browser's documents (`prefetch`).
    prefetches: prefetch::PrefetchCache,
    /// The CSP the next document committed in this frame inherits instead of what its URL would
    /// give (a `javascript:` result: the document it replaces), taken by that commit.
    csp_inherit_next: Option<(FrameKey, pyro_webapi::csp::InheritedCsp)>,
    /// Connection-Allowlist: the guard of a popup navigation its opener's allowlist let through
    /// (opener page, URL, the opener's document for its reports), which the popup's first
    /// navigation to that URL takes so each redirect hop is checked against the OPENER's list.
    /// Bounded; `start_document_fetch` takes its entry.
    /// The string result or script of a `window.open("javascript:...")` call, which runs once
    /// the embedder has made the popup page ([`Browser::adopt_popup`]). Weak: a popup nobody adopts keeps no ticket alive.
    pub(crate) popup_documents: Vec<(std::rc::Weak<pyro_webapi::PopupTicket>, (pyro_js::Realm, String))>,
    pub(crate) popup_allowlist_guards: Vec<(PageId, String, std::rc::Rc<pyro_webapi::PageDom>, std::sync::Arc<pyro_net::csp::RequestCsp>)>,
    /// Form POST body + content-type for a popup opened by `<form method="POST" target="_blank">`.
    pub(crate) popup_posts: Vec<(PageId, String, (Vec<u8>, String))>,
    /// Unstripped `data:` URLs for pending iframe navigations (`raw` preserved across `Url::parse`),
    /// keyed by `(frame, canonical_url)`.
    pub(crate) pending_data_urls: Vec<(frames::FrameKey, String, String)>,
    /// The Document-Isolation-Policy of the document a frame's navigation is about to commit
    /// (`Browser::commit_document` takes it).
    isolation_next: Option<(FrameKey, u8)>,
    /// The frame whose next commit follows a redirect chain that left its final origin (set by the
    /// loader right before the commit, taken by `commit_document`): the navigation starts no
    /// cross-document view transition and its `pageswap` has no activation.
    cross_origin_redirect_next: Option<FrameKey>,
    /// The frame whose next commit may NOT lend its document an old view transition state: its chain
    /// is not proven to stay at the final origin (no hop list: a local or embedder-supplied
    /// resource), or it switches the browsing context group (COOP). Set and taken like
    /// `cross_origin_redirect_next`.
    view_transition_blocked_next: Option<FrameKey>,
    /// The CSP `sandbox` flags the next document committed in this frame takes besides its
    /// response's (a `javascript:` result: those of the document it replaces, whose policies it
    /// has), taken by that commit.
    csp_sandbox_next: Option<(FrameKey, frames::Sandbox)>,
    /// The frame that started the navigation of a top-level frame to about:blank (HTML "navigate":
    /// the new document's cross-origin opener policy is its initiator's top-level document's), as
    /// (navigated frame, initiator), taken by that commit.
    blank_initiator: Option<(FrameKey, FrameKey)>,
    /// CSP `form-action` redirect guard for a form submission navigation, as (target frame, submitting document, guard).
    pending_form_action_guard: Option<(FrameKey, Rc<pyro_webapi::PageDom>, std::sync::Arc<pyro_net::csp::RequestCsp>)>,
    /// Speculation rules' document rules and eagerness triggers, per top-level document.
    pub(crate) document_rules: speculation_document_rules::DocumentRulesState,
    /// The speculation-rules prerenders of this browser's documents (`prerender`).
    prerenders: prerender::PrerenderCache,
    /// Pending HTTP 103 Early Hints preloads for in-flight document navigations, keyed by `(frame, loader_id)`.
    early_hints: std::collections::HashMap<(frames::FrameKey, String), std::rc::Rc<std::cell::RefCell<preload::EarlyHintsBundle>>>,
    /// Cross-origin child frames whose initial navigation was delayed by `prerender_gate` and
    /// must still send `Sec-Purpose: prefetch;prerender` once released on activation.
    delayed_prerender_frames: std::collections::HashSet<frames::FrameKey>,
    /// Required CSP restored from a local-scheme session history entry during traversal.
    traverse_local_required_csp: std::collections::HashMap<frames::FrameKey, String>,
    /// Origin restored from an `about:blank` session history entry during traversal.
    traverse_local_origin: std::collections::HashMap<frames::FrameKey, String>,
    /// `srcdoc` HTML restored from an `about:srcdoc` session history entry during traversal.
    traverse_local_srcdoc: std::collections::HashMap<frames::FrameKey, String>,
    /// `(P, E)`: the page `P` a prerender was made as is the tab `E` now (`prerender.rs`): every
    /// lookup of `P` (the closures and tasks of its documents) finds `E`'s page.
    aliases: Vec<(PageId, PageId)>,
    /// The frame whose `pageswap` fired already for the navigation under way (a prerender's
    /// activation fired it, then its rule set was removed and the navigation went on as an
    /// ordinary one): the commit does not fire it again (`fire_page_swap`).
    pageswap_fired: Option<FrameKey>,
    /// Progress callbacks for active partial (`BodyPart`) media fetches keyed by loader fetch id.
    part_progress: std::collections::HashMap<u64, std::rc::Rc<dyn Fn()>>,
    /// Stashed by `fetch_media` right before calling `register_completion`.
    pending_part_progress: Option<std::rc::Rc<dyn Fn()>>,
}

impl LoopState for Browser {
    fn after_task(&mut self) {
        self.checkpoint();
    }

    fn task_finished(&mut self, start: std::time::Instant, end: std::time::Instant) {
        if !pyro_webapi::perf::TASK_HOOKS {
            return;
        }
        // Every document of every page: the entry types of long tasks are per document.
        let depth = pyro_runtime::task_depth();
        let duration = end.saturating_duration_since(start).as_secs_f64() * 1000.0;
        let nested_ms = pyro_webapi::perf::task_accounted(depth, duration);
        // No document's script ran (no realm entered since the outermost task began): neither hook
        // attributes such a task (`longtask::on_task` and `loaf::on_task` both start with
        // `ran_script`, and a Long Animation Frame is made of script tasks), so no page is visited
        // and nothing is allocated. Nor is a short task, unless a module keeps books on every task.
        // The documents whose script ran are forgotten at the end of each outermost task
        // (`pyro_webapi::perf::longtask::ran_script` reads them); a nested task's belong to the
        // task it ran in.
        if (duration < pyro_webapi::perf::LONG_TASK_MS && !pyro_webapi::perf::TASK_BOOKKEEPING) || !pyro_js::entered_any() {
            if depth <= 1 {
                pyro_js::reset_entered();
            }
            return;
        }
        let pages: Vec<_> = self.pages.iter().map(|p| p.id).collect();
        let long = duration >= pyro_webapi::perf::LONG_TASK_MS;
        for id in pages {
            let Some(host) = self.page(id).map(|p| p.frames.clone()) else { continue };
            // Long Tasks: the frames of this page whose script ran, when others may observe it.
            let mut culprits: Vec<(FrameKey, bool)> = Vec::new();
            let mut observers: Vec<FrameKey> = Vec::new();
            let mut ran: Vec<(FrameKey, Rc<pyro_webapi::PageDom>, pyro_webapi::perf::TaskInfo)> = Vec::new();
            for key in host.keys() {
                let Some(dom) = host.page_dom(key) else { continue };
                // State only for the documents that ran script in this task.
                if !pyro_webapi::perf::ran_script(&dom) {
                    if long && host.has_children() {
                        observers.push(key);
                    }
                    continue;
                }
                let Some(nav) = self.doc(key).map(|state| state.nav.clone()) else { continue };
                let task = pyro_webapi::perf::TaskInfo { start: nav.time_at(start), end: nav.time_at(end), depth, nested_ms };
                if long && host.has_children() {
                    culprits.push((key, pyro_webapi::perf::loaf::ran_long_script_since(&dom, task.start)));
                }
                ran.push((key, dom, task));
            }
            // The one frame whose script made a long task (when several ran script: the only one
            // that ran a script of 5 ms or more); the others only touched it.
            let culprit = match culprits.as_slice() {
                [(only, _)] => Some(*only),
                many => {
                    let long_ones: Vec<FrameKey> = many.iter().filter(|(_, long_script)| *long_script).map(|(k, _)| *k).collect();
                    (long_ones.len() == 1).then(|| long_ones[0])
                }
            };
            for (key, dom, task) in &ran {
                let own = culprit.is_none_or(|c| c == *key);
                pyro_webapi::perf::task_finished_with(dom, task, own);
                // A frame that ran script, but not the culprit's, hears of the culprit like the
                // frames that ran none.
                if !own && depth <= 1 {
                    let (name, container) = host.longtask_view(*key, culprit);
                    pyro_webapi::perf::longtask::on_foreign_task(dom, task, name, container);
                }
            }
            // A frame that ran no script of a long task hears of the frames that did (Long Tasks
            // "report long tasks": the culprit frame's relation to the observer is its name).
            if culprits.is_empty() || depth > 1 {
                continue;
            }
            for key in observers {
                let Some(dom) = host.page_dom(key) else { continue };
                let Some(nav) = self.doc(key).map(|state| state.nav.clone()) else { continue };
                let (name, container) = host.longtask_view(key, culprit);
                let task = pyro_webapi::perf::TaskInfo { start: nav.time_at(start), end: nav.time_at(end), depth, nested_ms };
                pyro_webapi::perf::longtask::on_foreign_task(&dom, &task, name, container);
            }
        }
        if depth <= 1 {
            pyro_js::reset_entered();
        }
    }
}

/// The Reporting side of a browser context's network client: the `Report-To` groups responses carry and the
/// Network Error Logging reports of its requests (`pyro_net::ReportingSink`, called on the network thread)
/// are applied and sent on the browser's thread, in the order they arrived.
struct ContextReporting {
    handle: pyro_runtime::LoopHandle<Browser>,
    context: ContextId,
}

impl pyro_net::ReportingSink for ContextReporting {
    fn report_to(&self, url: &pyro_net::Url, value: &str) {
        let (url, value, context) = (url.clone(), value.to_owned(), self.context);
        let _ = self.handle.post(move |browser: &mut Browser| {
            if let Some(services) = browser.context_services(context) {
                pyro_webapi::reporting_store::apply_report_to(&services, &url, &value);
            }
        });
    }

    fn set_login(&self, url: &pyro_net::Url, value: &str) {
        let (url, value, context) = (url.clone(), value.to_owned(), self.context);
        let _ = self.handle.post(move |browser: &mut Browser| {
            if let Some(services) = browser.context_services(context) {
                services.fedcm_set_login(&url, &value);
            }
        });
    }

    fn network_error(&self, report: pyro_net::NelReport) {
        let context = self.context;
        let _ = self.handle.post(move |browser: &mut Browser| {
            if let (Some(services), Some(net)) = (browser.context_services(context), browser.context_net(context)) {
                pyro_webapi::reporting_store::send_network_error(&services, net, &report);
            }
        });
    }
}

impl Browser {
    /// A loaded page (single-frame or multi-frame) with nothing queued: every step of the
    /// checkpoint below would be a no-op. Checked first because the checkpoint runs after every
    /// task and CDP command.
    fn page_idle(p: &Page) -> bool {
        if p.root_dirty.get()
            || !p.main_frame.loaded
            || p.nav.has_pending_frame_url()
            || p.frames.has_retired()
            || p.frames.has_pending_checkpoint_work()
            || p.document.images.has_checkpoint_work()
        {
            return false;
        }
        {
            let Ok(dom) = p.frames.dom.try_borrow() else { return false };
            if dom.has_iframe_events()
                || dom.has_media_events()
                || dom.has_resource_events()
                || dom.has_pending_base_checks()
            {
                return false;
            }
        }
        if !p.main_frame.page_dom.as_ref().is_none_or(|d| d.quiet_since_last_task()) {
            return false;
        }
        if p.frames.has_children() {
            let Ok(children) = p.frames.children.try_borrow() else { return false };
            for d in children.values() {
                if !d.main_frame.loaded
                    || d.nav.has_pending_frame_url()
                    || d.images.has_checkpoint_work()
                    || !d.main_frame.page_dom.as_ref().is_none_or(|pd| pd.quiet_since_last_task())
                {
                    return false;
                }
            }
        }
        true
    }

    /// Paint Timing: with the paint module (`pyro_webapi::perf::paint`) the entries are reported
    /// from rendering updates, so here the document only asks for one while it still has no
    /// `first-contentful-paint` (after each task that changed something: a page with no
    /// `requestAnimationFrame` and no observer gets its frame too, and a document that sits still
    /// asks for nothing). Without the module the first safe point with a body and no render block
    /// is the first paint (HTML: a render-blocked document has no rendering opportunity).
    fn note_first_paint(&mut self, key: frames::FrameKey) {
        let Some(state) = self.doc(key) else { return };
        if pyro_webapi::perf::paint::ENABLED {
            let Some(bindings) = state.main_frame.page_dom.clone() else { return };
            drop(state);
            // The modules that must see every paint (not only the first) ask for frames too, while
            // the document changed since its last scan.
            let wanted = pyro_webapi::perf::paint::wants_frame(&bindings)
                || pyro_webapi::perf::element::wants_frame(&bindings)
                || pyro_webapi::perf::container::wants_frame(&bindings)
                || pyro_webapi::perf::lcp::wants_frame(&bindings)
                || pyro_webapi::perf::shift::wants_frame(&bindings)
                || pyro_webapi::perf::softnav::wants_frame(&bindings);
            if wanted && !bindings.is_disposed() {
                let has_body =
                    bindings.dom.try_borrow().is_ok_and(|dom| dom.body(bindings.document()).ok().flatten().is_some());
                if has_body {
                    pyro_webapi::perf::timeline::request_rendering(&bindings);
                }
            }
            return;
        }
        if state.nav.first_paint().is_some() {
            return;
        }
        let (Some(bindings), nav) = (state.main_frame.page_dom.clone(), state.nav.clone()) else { return };
        drop(state);
        let has_body =
            bindings.dom.try_borrow().is_ok_and(|dom| dom.body(bindings.document()).ok().flatten().is_some());
        if has_body && !bindings.render_blocked() {
            nav.note_first_paint();
        }
    }

    /// Owner-thread safe point after synchronous host/inspector JavaScript.
    /// Call only after releasing DOM borrows. Event-loop tasks invoke it automatically.
    /// Input an embedder dispatched itself (an automation client's click or key press) ran script
    /// between `start` and `end` outside any event-loop task: the document sees it as the task it
    /// is (Long Tasks and Long Animation Frames, whose hooks the loop calls for its own tasks).
    /// Nothing happens inside a loop task, which is accounted when it ends.
    pub fn direct_task_finished(&mut self, start: Instant, end: Instant) {
        if pyro_runtime::task_depth() == 0 {
            <Self as LoopState>::task_finished(self, start, end);
        }
    }

    pub fn checkpoint(&mut self) {
        let n = self.engine.drain_finalized();
        *self.released_payloads.borrow_mut() += n as u64;
        // The task is over for every page, idle ones too (skipped below): their document
        // timelines read the clock again in the next task.
        for page in &self.pages {
            if let Some(dom) = page.main_frame.page_dom.as_ref() {
                dom.end_task_time();
            }
        }
        let pages: smallvec::SmallVec<[PageId; 4]> = self.pages.iter().filter(|p| !Self::page_idle(p)).map(|p| p.id).collect();
        for id in pages {
            let Some(host) = self.page(id).map(|p| p.frames.clone()) else { continue };
            self.sync_root(id);
            // Resource events are queued per page; one drain covers every frame.
            self.drain_dom_resources(id.into());
            for key in host.keys() {
                if let Some(bindings) = host.page_dom(key) {
                    bindings.after_task();
                    // A task that ran under a followed user interaction (Soft Navigations) asks for the
                    // rendering update that judges what it changed.
                    if pyro_webapi::perf::softnav::ENABLED {
                        pyro_webapi::perf::softnav::after_task(&bindings);
                    }
                }
                if key.child.is_some() {
                    self.apply_same_document_url(key);
                }
            }
            host.drain_retired();
            for key in host.keys() {
                self.fire_load_if_ready(key);
                self.note_first_paint(key);
            }
        }
        // Document rules of speculation rules follow the links the tasks above changed.
        self.document_rules_after_task();
        // The script the checkpoint ran (observer callbacks, `load` events) or a host command
        // ran before it belongs to no task body: it is not attributed to the next task
        // (`pyro_webapi::perf::longtask::ran_script`). The checkpoint of a nested task leaves
        // it to the outer task.
        if pyro_webapi::perf::TASK_HOOKS && pyro_runtime::task_depth() <= 1 {
            pyro_js::reset_entered();
        }
    }
}

/// Maximum interval between services of the thread's native run loop while
/// the JavaScriptCore VM exists (macOS; see `pyro_runtime` docs). Diagnostic-
/// backed initial policy: up to 4 idle wakes/s per browser thread.
#[cfg(target_os = "macos")]
const JSC_RUNLOOP_SERVICE_MAX_IDLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Where a dropped [`Browser`] leaves its engine ([`BrowserThread::return_engine`]).
pub type EngineSlot = Rc<RefCell<Option<Engine>>>;

/// What [`Engine::heap_counts`] read on the first engine a browser thread of
/// this process made, right after its classes were registered: what
/// [`Engine::recycle`] compares a used engine with. Every browser thread
/// builds its engine the same way, so one reading stands for all.
static CLEAN_HEAP: std::sync::OnceLock<Option<pyro_js::HeapCounts>> = std::sync::OnceLock::new();

/// The heap of an engine [`BrowserThread::new`] just made; `None` before
/// the first one, and when the JavaScriptCore in use cannot tell.
pub fn clean_heap() -> Option<pyro_js::HeapCounts> {
    CLEAN_HEAP.get().copied().flatten()
}

/// Returns this thread's browser state to what a new thread has, after its
/// [`BrowserThread`] was dropped and before another is made on it: the page
/// clock (virtual time, a frozen clock) and the eager animation frames.
/// `Err` names state that is not this function's to clear and is still there.
pub fn reset_thread() -> Result<(), &'static str> {
    if frames::has_spare_realm() {
        return Err("a spare realm is still held");
    }
    clock::reset();
    window::reset_eager_frames();
    Ok(())
}

/// A browser thread's loop plus its state.
pub struct BrowserThread {
    pub event_loop: EventLoop<Browser>,
    pub browser: Browser,
}

impl BrowserThread {
    /// Creates the engine for the current thread (one per thread).
    pub fn new() -> Result<BrowserThread, JsError> {
        Self::with_engine(None)
    }

    /// [`BrowserThread::new`] around `engine` when given: an engine an
    /// earlier `BrowserThread` of this thread made and left
    /// ([`BrowserThread::return_engine`]), which [`Engine::recycle`] has
    /// accepted since. Its classes are registered already.
    pub fn with_engine(engine: Option<Engine>) -> Result<BrowserThread, JsError> {
        let engine = match engine {
            Some(engine) => engine,
            None => {
                let engine = Self::new_engine()?;
                CLEAN_HEAP.get_or_init(|| engine.heap_counts());
                engine
            }
        };
        Ok(Self::around(engine))
    }

    fn new_engine() -> Result<Engine, JsError> {
        let engine = Engine::new()?;
        pyro_webapi::register(&engine);
        engine.register::<frames::CrossWindow>();
        engine.register::<frames::WindowShield>();
        engine.set_cross_origin_proxy_delegate(frames::cross_origin_proxy_delegate);
        engine.register::<frames::CrossLocation>();
        engine.register::<Window>();
        engine.register::<Location>();
        engine.register::<History>();
        engine.register::<Performance>();
        engine.register::<pyro_webapi::performance::PerformanceEntry>();
        engine.register::<pyro_webapi::performance::PerformancePaintTiming>();
        engine.register::<pyro_webapi::performance::PerformanceScrollTiming>();
        engine.register::<pyro_webapi::performance::VisibilityStateEntry>();
        engine.register::<pyro_webapi::performance::PerformanceBackForwardCacheRestoration>();
        engine.register::<pyro_webapi::performance::PerformanceMark>();
        engine.register::<pyro_webapi::performance::PerformanceMeasure>();
        engine.register::<pyro_webapi::performance::PerformanceResourceTiming>();
        engine.register::<pyro_webapi::server_timing::PerformanceServerTiming>();
        engine.register::<pyro_webapi::performance::PerformanceNavigationTiming>();
        engine.register::<pyro_webapi::performance::PerformanceTimingConfidence>();
        engine.register::<pyro_webapi::performance::NotRestoredReasonsClass>();
        engine.register::<pyro_webapi::performance::NotRestoredReasonDetailsClass>();
        engine.register::<nav::PerformanceTiming>();
        engine.register::<nav::PerformanceNavigation>();
        Ok(engine)
    }

    fn around(engine: Engine) -> BrowserThread {
        let event_loop = EventLoop::new();
        // The system JavaScriptCore binds this VM's timers to this thread's
        // run loop; the loop services it at a bounded interval for the VM's
        // whole lifetime (closed-page garbage lives in the VM, not in open
        // pages). The source build's timers use WTF's run loop instead, and
        // a fork child must not touch CoreFoundation's run loop at all.
        #[cfg(target_os = "macos")]
        let event_loop = {
            let mut event_loop = event_loop;
            if !pyro_js::sys::SOURCE_BUILD {
                event_loop.enable_native_runloop_service(JSC_RUNLOOP_SERVICE_MAX_IDLE);
            }
            event_loop
        };
        let browser = Browser {
            engine: std::mem::ManuallyDrop::new(engine),
            engine_return: None,
            sched: event_loop.scheduler(),
            pages: Vec::new(),
            observer: Rc::new(RefCell::new(None)),
            next_id: Rc::new(Cell::new(1)),
            started: Instant::now(),
            layout_stores: Vec::new(),
            released_payloads: RefCell::new(0),
            handle: event_loop.handle(),
            loader: None,
            contexts: vec![ContextState {
                id: DEFAULT_CONTEXT,
                loader: None,
                net: None,
                layout_bodies: Default::default(),
                local_storage: Default::default(),
                services: Default::default(),
                init_scripts: Vec::new(),
                visited_urls: std::collections::HashSet::new(),
            }],
            net_config: None,
            ignore_certificate_errors: false,
            local_storage_seed: Default::default(),
            completions: std::collections::HashMap::new(),
            delivering_stream_id: None,
            streaming_docs: std::collections::HashMap::new(),
            streaming_templates: std::collections::HashMap::new(),
            template_fetches: std::collections::HashMap::new(),
            ready_responses: Default::default(),
            prefetches: Default::default(),
            csp_inherit_next: None,
            popup_documents: Vec::new(),
            popup_allowlist_guards: Vec::new(),
            popup_posts: Vec::new(),
            pending_data_urls: Vec::new(),
            isolation_next: None,
            cross_origin_redirect_next: None,
            view_transition_blocked_next: None,
            csp_sandbox_next: None,
            blank_initiator: None,
            pending_form_action_guard: None,
            document_rules: Default::default(),
            prerenders: Default::default(),
            early_hints: std::collections::HashMap::new(),
            delayed_prerender_frames: std::collections::HashSet::new(),
            traverse_local_required_csp: std::collections::HashMap::new(),
            traverse_local_origin: std::collections::HashMap::new(),
            traverse_local_srcdoc: std::collections::HashMap::new(),
            aliases: Vec::new(),
            pageswap_fired: None,
            part_progress: std::collections::HashMap::new(),
            pending_part_progress: None,
        };
        // The VM's deferred work (WebAssembly.compile/instantiate settling, finished on a
        // compilation thread) runs in a task of this loop: JavaScriptCore would run it from a WTF
        // run loop nothing runs here. One task per wake while none is queued.
        let handle = event_loop.handle();
        let queued = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        browser.engine.set_deferred_work_waker(move || {
            if queued.swap(true, std::sync::atomic::Ordering::AcqRel) {
                return;
            }
            let queued = queued.clone();
            let _ = handle.post(move |b: &mut Browser| {
                queued.store(false, std::sync::atomic::Ordering::Release);
                b.engine.run_deferred_work();
            });
        });
        BrowserThread { event_loop, browser }
    }

    /// When this thread's browser is dropped, its engine is left in `slot`
    /// instead of being destroyed. The taker calls [`Engine::recycle`] once
    /// everything else of the thread is gone, and drops an engine it refuses.
    pub fn return_engine(&mut self, slot: EngineSlot) {
        self.browser.engine_return = Some(slot);
    }

    pub fn handle(&self) -> LoopHandle<Browser> {
        self.event_loop.handle()
    }

    /// Enables real document loading: every browser context (including the
    /// default one) gets its own pyro-net client (I/O thread, cookie jar).
    pub fn enable_network(&mut self, config: pyro_net::NetConfig) -> std::io::Result<()> {
        self.browser.net_config = Some(config);
        self.browser.attach_network(DEFAULT_CONTEXT)
    }

    /// Preloads local storage: every browser context (the existing ones and
    /// those created later) gets `seed`'s entries. Existing areas keep their
    /// other keys; no `storage` events fire.
    pub fn set_local_storage_seed(&mut self, seed: pyro_webapi::StorageSeed) {
        for context in &self.browser.contexts {
            context.local_storage.seed(&seed);
        }
        self.browser.local_storage_seed = seed;
    }

    /// Runs tasks/timers until idle or the deadline.
    pub fn run_until_idle(&mut self, deadline: Option<Instant>) -> RunOutcome {
        self.browser.checkpoint();
        self.event_loop.run_until_idle(&mut self.browser, deadline)
    }

    pub fn run_until(&mut self, deadline: Option<Instant>, done: impl FnMut(&mut Browser) -> bool) -> RunOutcome {
        self.browser.checkpoint();
        self.event_loop.run_until(&mut self.browser, deadline, false, done)
    }
}

impl Browser {
    pub fn scheduler(&self) -> Scheduler<Browser> {
        self.sched.clone()
    }

    /// Virtual time ([`clock`]): moves the page clock and every pending
    /// timer `by` ahead.
    pub fn advance_time(&self, by: Duration) {
        self.sched.advance_timers(by);
        clock::skip(by);
    }

    /// Explicitly advances this browser thread's clock, without enabling automatic jumps.
    pub fn advance_time_explicit(&self, by: Duration) -> Result<(), JsError> {
        self.enable_page_clock()?;
        self.advance_time(by);
        Ok(())
    }

    /// Makes `Date` read the page clock in every realm (new realms do once
    /// it is on).
    fn enable_page_clock(&self) -> Result<(), JsError> {
        if !clock::page_clock_enabled() {
            for page in &self.pages {
                for info in self.frames(page.id) {
                    if let Some(frame) = self.frame(page.id, &info.id) {
                        // A deferred realm's setup reads the clock's state when it is made.
                        for realm in frame.realms.iter().filter(|r| !r.realm.is_deferred()) {
                            realm.realm.scope()?.eval(
                                clock::DATE_SCRIPT,
                                Some("pyro://internal/clock.js"),
                                1,
                            )?;
                        }
                    }
                }
            }
            clock::enable_manual();
        }
        Ok(())
    }

    /// Virtual time policy (`Emulation.setVirtualTimePolicy`), for this
    /// browser thread: freezes the page clock (`Date`, `performance.now()`)
    /// and holds every delayed timer; from then on time only moves through
    /// [`Browser::advance_virtual_time`]. `initial_wall_ms` sets `Date`'s
    /// time the first time. Returns false if it was already paused.
    pub fn pause_virtual_time(&self, initial_wall_ms: Option<f64>) -> Result<bool, JsError> {
        if clock::frozen() {
            return Ok(false);
        }
        self.enable_page_clock()?;
        clock::freeze(initial_wall_ms);
        // Held timers keep their distance to the virtual now, a year ahead
        // of the real time, so none comes due on its own.
        const HOLD: Duration = Duration::from_secs(365 * 24 * 3600);
        self.sched.delay_timers(HOLD);
        self.sched.set_virtual_now(Some(Instant::now() + HOLD));
        Ok(true)
    }

    /// Virtual time: how far ahead the next delayed timer is (zero when
    /// one is due); `None` without virtual time or timers.
    pub fn next_virtual_timer(&self) -> Option<Duration> {
        let now = self.sched.virtual_now()?;
        Some(self.sched.next_timer_deadline()?.saturating_duration_since(now))
    }

    /// Virtual time: moves the page clock `by` ahead. Returns the virtual
    /// now, by which timers are due ([`pyro_runtime::EventLoop::run_timer_due_by`]).
    pub fn advance_virtual_time(&self, by: Duration) -> Option<Instant> {
        let now = self.sched.virtual_now()? + by;
        self.sched.set_virtual_now(Some(now));
        clock::skip(by);
        Some(now)
    }

    /// Cross-thread handle to this browser's loop.
    pub fn loop_handle(&self) -> LoopHandle<Browser> {
        self.handle.clone()
    }

    pub fn set_observer(&mut self, observer: Option<Rc<dyn PageObserver>>) {
        *self.observer.borrow_mut() = observer;
    }

    pub fn set_engine_hooks(&self, hooks: Option<Rc<dyn EngineHooks>>) {
        self.engine.set_hooks(hooks);
    }

    pub(crate) fn next_completion_id(&self) -> u64 {
        self.next()
    }

    fn next(&self) -> u64 {
        let n = self.next_id.get();
        self.next_id.set(n + 1);
        n
    }

    /// Seconds since the browser started (monotonic CDP event timestamps).
    pub fn timestamp(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub(crate) fn emit(&self, page: PageId, event: PageEvent) {
        emit_to(&self.observer, page, &event);
    }

    /// Creates a page showing `about:blank` (with an executable main realm,
    /// unlike the pinned upstream build TOS works around).
    /// Creates a page in the default context.
    pub fn create_page(&mut self) -> Result<PageId, JsError> {
        self.create_page_in(DEFAULT_CONTEXT)
    }

    /// Creates an isolated browser context with its own network state.
    pub fn create_context(&mut self) -> std::io::Result<ContextId> {
        self.create_context_inner(ContextNet::default())
    }

    /// `create_context` with its own proxy setting (`None`: no proxy) instead
    /// of the browser's.
    pub fn create_context_with_proxy(&mut self, proxy: Option<pyro_net::ProxyConfig>) -> std::io::Result<ContextId> {
        self.create_context_inner(ContextNet { proxy: Some(proxy), user_agent: None })
    }

    /// `create_context` with network settings of its own instead of the
    /// browser's (see [`ContextNet`]).
    pub fn create_context_with(&mut self, net: ContextNet) -> std::io::Result<ContextId> {
        self.create_context_inner(net)
    }

    fn create_context_inner(&mut self, net: ContextNet) -> std::io::Result<ContextId> {
        let id = ContextId(self.next() as u32);
        let local_storage = pyro_webapi::StorageNamespace::seeded(&self.local_storage_seed);
        self.contexts.push(ContextState {
            id,
            loader: None,
            net: None,
            layout_bodies: Default::default(),
            local_storage,
            services: Default::default(),
            init_scripts: Vec::new(),
            visited_urls: std::collections::HashSet::new(),
        });
        if self.net_config.is_some() {
            self.attach_network_with(id, net)?;
        }
        Ok(id)
    }

    fn attach_network(&mut self, id: ContextId) -> std::io::Result<()> {
        self.attach_network_with(id, ContextNet::default())
    }

    fn attach_network_with(&mut self, id: ContextId, net: ContextNet) -> std::io::Result<()> {
        let mut config = self.net_config.clone().unwrap_or_default();
        let own_identity = net.proxy.is_some() || net.user_agent.is_some();
        if let Some(proxy) = net.proxy {
            config.proxy = proxy;
        }
        if let Some(user_agent) = net.user_agent {
            config.user_agent = user_agent;
        }
        if own_identity {
            // The opt-in cross-context asset cache would answer its requests
            // with what other identities fetched, through their proxies.
            config.shared_asset_cache = None;
        }
        let layout_bodies = self.layout_bodies_for(own_identity, &config);
        let client = pyro_net::NetClient::new(config)?;
        client.set_ignore_certificate_errors(self.ignore_certificate_errors);
        client.set_reporting_sink(Some(std::sync::Arc::new(ContextReporting { handle: self.loop_handle(), context: id })));
        // `Clear-Site-Data: "storage"` is seen on the network thread; the storage lives on this one.
        let handle = self.loop_handle();
        client.set_clear_storage_sink(Some(std::sync::Arc::new(move |origin: &str| {
            let origin = origin.to_owned();
            let _ = handle.post(move |browser: &mut Browser| browser.clear_origin_storage(id, &origin));
        })));
        client.set_clear_cookies_sink(Some(std::sync::Arc::new(|origin: &str| {
            pyro_webapi::rotate_origin_device_salt(origin);
        })));
        let part_handle = self.loop_handle();
        client.set_clear_storage_partition_sink(Some(std::sync::Arc::new(move |key: &str| {
            let key = key.to_owned();
            let _ = part_handle.post(move |browser: &mut Browser| browser.clear_origin_storage(id, &key));
        })));
        let exec_handle = self.loop_handle();
        client.set_clear_execution_contexts_sink(Some(std::sync::Arc::new(move |origin: &str| {
            let origin = origin.to_owned();
            let _ = exec_handle.post(move |browser: &mut Browser| browser.reload_origin_contexts(id, &origin));
        })));
        client.set_dbsc_keys(Some(pyro_webapi::dbsc_keys()));
        let dbsc_handle = self.loop_handle();
        client.set_dbsc_observer_sink(Some(std::sync::Arc::new(move |session| {
            let _ = dbsc_handle.post(move |browser: &mut Browser| browser.dispatch_dbsc_registration(id, session));
        })));
        let idle_handle = self.loop_handle();
        let idle_queued = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        client.set_activity_idle_waker(Some(std::sync::Arc::new(move || {
            if idle_queued.swap(true, std::sync::atomic::Ordering::AcqRel) {
                return;
            }
            let idle_queued = idle_queued.clone();
            let _ = idle_handle.post(move |_: &mut Browser| {
                idle_queued.store(false, std::sync::atomic::Ordering::Release);
            });
        })));
        if let Some(c) = self.contexts.iter_mut().find(|c| c.id == id) {
            c.loader = Some(Rc::new(NetLoader::new(client.clone())));
            c.net = Some(client);
            c.layout_bodies = layout_bodies;
        }
        Ok(())
    }

    pub(crate) fn dispatch_dbsc_registration(&self, context: ContextId, session: pyro_net::DbscObservedSession) {
        let mut doms = Vec::new();
        for page in &self.pages {
            if page.context != context {
                continue;
            }
            for key in page.frames.keys() {
                if let Some(dom) = page.frames.page_dom(key) {
                    doms.push(dom);
                }
            }
        }
        for dom in doms {
            pyro_webapi::dbsc_observer::notify_registration(&dom, &session);
        }
    }

    /// The layout bodies of a context going out with `config` (see
    /// `pyro_dom::layout::SubresourceBodies`). One with a proxy or user agent
    /// of its own (`own_identity`) gets bodies of its own, gone with it: a
    /// scraper's identities share nothing, not even two through the same
    /// proxy (each may be a session of its own). The contexts that go out as
    /// the browser does share one set per process and browser-wide proxy and
    /// user agent, kept for the process's life, so that a later context,
    /// connection or fork lays out with them at once, as before contexts had
    /// identities of their own.
    fn layout_bodies_for(
        &mut self,
        own_identity: bool,
        config: &pyro_net::NetConfig,
    ) -> std::sync::Arc<pyro_dom::layout::SubresourceBodies> {
        // pyro: this browser's stores only: a process-wide store let another browser's documents,
        // whose ids come from their own counters and may equal these, write, fail or forget this
        // browser's entries (security review cycle 5).
        if own_identity {
            return Default::default();
        }
        let identity = (config.proxy.clone(), config.user_agent.clone());
        if let Some((_, bodies)) = self.layout_stores.iter().find(|(i, _)| *i == identity) {
            return bodies.clone();
        }
        let bodies = std::sync::Arc::<pyro_dom::layout::SubresourceBodies>::default();
        self.layout_stores.push((identity, bodies.clone()));
        bodies
    }

    /// Closes a context: its pages are closed and its network client dropped.
    /// The default context cannot be closed.
    pub fn close_context(&mut self, id: ContextId) -> bool {
        if id == DEFAULT_CONTEXT {
            return false;
        }
        let pages: Vec<PageId> = self.pages.iter().filter(|p| p.context == id).map(|p| p.id).collect();
        for p in pages {
            self.close_page(p);
        }
        let before = self.contexts.len();
        self.contexts.retain(|c| {
            if c.id == id {
                c.services.close();
            }
            c.id != id
        });
        // Prefetches of a context that is gone.
        self.sweep_prefetches();
        before != self.contexts.len()
    }

    /// Accepts any HTTPS certificate in every context, including contexts
    /// created later (browser-wide `Security.setIgnoreCertificateErrors`).
    pub fn set_ignore_certificate_errors(&mut self, ignore: bool) {
        self.ignore_certificate_errors = ignore;
        for net in self.contexts.iter().filter_map(|c| c.net.as_ref()) {
            net.set_ignore_certificate_errors(ignore);
        }
    }

    /// The context's network client (cookies, interception, events).
    pub fn context_net(&self, id: ContextId) -> Option<&pyro_net::NetClient> {
        self.contexts.iter().find(|c| c.id == id)?.net.as_ref()
    }

    /// Loader used by `page`: its context's, else the browser default.
    pub(crate) fn loader_for(&self, page: impl Into<PageId>) -> Option<Rc<dyn ResourceLoader>> {
        let ctx = self.page(page.into()).map(|p| p.context).unwrap_or(DEFAULT_CONTEXT);
        self.contexts.iter().find(|c| c.id == ctx).and_then(|c| c.loader.clone()).or_else(|| self.loader.clone())
    }

    /// Fetches a sub-resource of `page`'s current document through its
    /// context's loader (cookies, mocks, HTTP cache; CDP sees the request),
    /// for a renderer that needs bytes the DOM does not keep (screenshots:
    /// images, fonts, imported sheets). `done` runs on this thread.
    pub fn fetch_subresource(&mut self, page: PageId, url: String, kind: ResourceKind, done: FetchDone) {
        self.fetch_subresource_with(page, url, kind, false, done)
    }

    /// [`Browser::fetch_subresource`], with `cors` in CORS mode with credentials only to the same
    /// origin (`crossorigin="anonymous"`, as `shape-outside` images load).
    pub fn fetch_subresource_with(&mut self, page: PageId, url: String, kind: ResourceKind, cors: bool, done: FetchDone) {
        let options = SubresourceOptions { crossorigin: cors.then(|| "anonymous".to_owned()), ..Default::default() };
        self.fetch_subresource_options(page, url, kind, options, done)
    }

    /// pyro: [`Browser::fetch_subresource`] made as `options` say (a CSS `url()`'s request URL
    /// modifiers): a response that fails the CORS check or the integrity check is an error.
    pub fn fetch_subresource_options(
        &mut self,
        page: PageId,
        url: String,
        kind: ResourceKind,
        options: SubresourceOptions,
        done: FetchDone,
    ) {
        // pyro: (a style sheet's request comes with its sheet's `Referrer-Policy` already: the
        // renderer takes it from the sheet object that made it, never looked up here by URL.)
        // A frame document's request is that frame's (by its id, never by a URL, which several
        // frames can share), the page's otherwise; a client that names no frame of the page
        // sends nothing.
        let built = self.page(page).and_then(|p| match options.client.as_deref() {
            None => Some((
                subresource_request_with(&p.main_frame, page, url.clone(), kind, &options),
                p.main_frame.origin.clone(),
            )),
            Some(client) => {
                let (frame_id, loader) = client.split_once('#')?;
                let key = p.frames.key_of(frame_id)?;
                p.frames
                    .with_frame(key, |f| {
                        (f.loader_id.0 == loader).then(|| {
                            (subresource_request_with(f, page, url.clone(), kind, &options), f.origin.clone())
                        })
                    })
                    .flatten()
            }
        });
        let Some((request, origin)) = built else {
            self.scheduler().post(pyro_runtime::TaskSource::Networking, move |b| done(b, Err("page is gone".into())));
            return;
        };
        let cors = options.crossorigin.is_some();
        let document_origin = origin.clone();
        let done: FetchDone = match options.integrity {
            None => done,
            Some(integrity) => {
                Box::new(move |b, result| {
                    let result = result.and_then(|r| match loader::integrity_error(&r, Some(&integrity), cors, &origin) {
                        Some(message) => Err(message),
                        None => Ok(r),
                    });
                    done(b, result)
                })
            }
        };
        // pyro: the tainting the response is used with is the final origin's, as the document's own
        // layout fetches take it (`loader::is_opaque`: a no-cors redirect through another origin, or
        // a loader that does not report it, is opaque though the response says otherwise).
        let done: FetchDone = Box::new(move |b, result| {
            done(b, result.map(|mut r| {
                r.opaque = loader::is_opaque(&r, cors, &document_origin);
                r
            }))
        });
        let Some(loader) = self.loader_for(page) else {
            self.scheduler()
                .post(pyro_runtime::TaskSource::Networking, move |b| done(b, Err("no resource loader".into())));
            return;
        };
        if kind == ResourceKind::Image {
            let frame = options.client.as_deref().and_then(|client| self.live_client_frame(page, client)).map_or_else(|| page.into(), |pair| pair.0);
            if let Some(cancel) = self.dispatch_image(frame, &loader, request, done, true) { cancel.disarm(); }
        } else {
            loader.fetch(self, request, done);
        }
    }

    /// Loads what the layout of `frame`'s document is laid out with (an
    /// image, a font, an imported sheet) as [`Browser::fetch_subresource`]
    /// does for the renderer: through the page's browser context (its proxy,
    /// user agent, cookies, headers, offline state and interception),
    /// attributed to that document's frame. Only while that document (the one
    /// `loader` loaded) is the frame's; otherwise `done` is dropped uncalled.
    /// `done` gets the body of a 2xx response.
    pub(crate) fn fetch_layout_subresource(
        &mut self,
        frame: FrameKey,
        loader: &LoaderId,
        url: String,
        kind: ResourceKind,
        options: SubresourceOptions,
        done: Box<dyn FnOnce(Result<pyro_dom::layout::LayoutBody, String>) + Send>,
    ) {
        let (mut request, origin) = {
            let Some(state) = self.doc(frame) else { return };
            if state.main_frame.loader_id != *loader {
                return;
            }
            (
                subresource_request_with(&state.main_frame, frame.page, url, kind, &options),
                state.main_frame.origin.clone(),
            )
        };
        // Resource Timing: what a same-origin style sheet's `url()` or `@import` fetches has an
        // entry, initiator type "css"; subresources fetched by a cross-origin stylesheet must not
        // appear in the timeline (WPT no-entries-for-cross-origin-css-fetched*).
        let same_origin_css = request
            .referrer
            .as_deref()
            .and_then(|r| pyro_net::Url::parse(r).ok())
            .and_then(|r| pyro_net::Url::parse(&origin).ok().map(|d| r.origin() == d.origin()))
            .unwrap_or(true);
        let already_fetched_sheet = kind == ResourceKind::Stylesheet
            && self.doc(frame).is_some_and(|d| d.stylesheets.has_fetched(&request.url));
        request.initiator = (same_origin_css && !already_fetched_sheet)
            .then_some(pyro_webapi::resource_timing::Initiator::Css);
        if request.initiator.is_some() {
            request.initiator_url = request.referrer.clone();
        }
        let cors = options.crossorigin.is_some();
        if kind == ResourceKind::Image && options.integrity.is_none() {
            let shape = speculate::Shape::of(self, &request).expect("whole image");
            if let (Some(state), Some(bodies)) = (self.doc(frame), self.layout_bodies(frame.page)) {
                let raw = pyro_dom::layout::SubresourceOptions {
                    crossorigin: options.crossorigin.clone(), integrity: None, referrer: options.referrer.clone(),
                    referrer_policy: options.referrer_policy.map(|policy| policy.as_str().to_owned()),
                };
                let slot = pyro_dom::layout::LayoutBodyKey::new(&document_client(&state.main_frame), &request.url, &raw, pyro_dom::layout::SubresourceKind::Image);
                bodies.image_dispatched(&slot, shape.referrer_source.map(Into::into), shape.policy.as_str().to_owned());
            }
        }
        let integrity = options.integrity;
        let Some(resource_loader) = self.loader_for(frame) else {
            done(Err("no resource loader".into()));
            return;
        };
        let environment = self.frame_document_encoding(frame);
        let req_url = request.url.clone();
        let loader_id = loader.clone();
        let completion: FetchDone = Box::new(move |browser, result| {
                done(result.and_then(|r| {
                    // pyro: a response that fails its integrity check (`integrity()`) is an error.
                    if let Some(message) = loader::integrity_error(&r, integrity.as_deref(), cors, &origin) {
                        return Err(message);
                    }
                    match r.status {
                        // pyro: the body with its URL after redirects (a sheet resolves its URLs
                        // against it), its tainting and its status, together, after the checks.
                        200..=299 => {
                            if kind == ResourceKind::Image
                                && (r.url.starts_with("http://") || r.url.starts_with("https://"))
                                && r.mime != "image/svg+xml"
                                && r.body.trim_ascii_start().starts_with(b"<")
                            {
                                return Err("SVG image requires image/svg+xml MIME type".into());
                            }
                            if kind == ResourceKind::Image && r.body.len() <= 64 * 1024 * 1024 {
                                if browser.doc(frame).is_some_and(|s| s.main_frame.loader_id == loader_id) {
                                    if let Some(bindings) = browser.page(frame.page).and_then(|p| p.frames.page_dom(frame)) {
                                        let clean = cors || (!r.opaque && browser.image_origin_clean(frame, &r.url));
                                        let natural = pyro_dom::image::dimensions(&r.body).map(|(w, h)| (w as f64, h as f64));
                                        let frag = url::Url::parse(&r.url).ok().and_then(|u| u.fragment().map(str::to_owned));
                                        bindings.remember_available_image(
                                            &req_url,
                                            0,
                                            pyro_webapi::AvailableImage {
                                                request_referrer: None,
                                                natural,
                                                reported: None,
                                                bytes: bindings.retain_image_source(r.body.clone()).map(|bytes| (bytes, clean)),
                                                fragment: frag,
                                                animated: natural.is_some() && pyro_raster::is_animated_image(&r.body),
                                            },
                                        );
                                    }
                                }
                            }
                            let (final_url, opaque, status) = (r.url.clone(), loader::is_opaque(&r, cors, &origin), r.status);
                            let referrer_policy = r.referrer_policy.map(|p| p.as_str().to_owned());
                            if kind == ResourceKind::Image {
                                let dims = pyro_dom::image::dimensions(&r.body)
                                    .map(|(w, h)| (f64::from(w), f64::from(h)))
                                    .or_else(|| images::svg_size(&r.body))
                                    .unwrap_or((0.0, 0.0));
                                if let Some(bindings) = browser.page(frame.page).and_then(|p| p.frames.page_dom(frame)) {
                                    bindings.record_css_image_dimensions(&req_url, dims);
                                    if final_url != req_url {
                                        bindings.record_css_image_dimensions(&final_url, dims);
                                    }
                                }
                            } else if kind == ResourceKind::Font {
                                if let Some(bindings) = browser.page(frame.page).and_then(|p| p.frames.page_dom(frame)) {
                                    bindings.note_web_font_loaded();
                                }
                            }
                            let content_dpr_bits = r.content_dpr.map(|d| (d as f32).to_bits());
                            let bytes = if kind == ResourceKind::Image { r.body } else { std::sync::Arc::new(r.render_body(environment.as_slice())) };
                            Ok(pyro_dom::layout::LayoutBody { image_lease: None, bytes, final_url, opaque, status, referrer_policy, content_dpr_bits })
                        }
                        status => Err(format!("HTTP {status}")),
                    }
                }))
            });
        if kind == ResourceKind::Image {
            if let Some(cancel) = self.dispatch_image(frame, &resource_loader, request, completion, true) { cancel.disarm(); }
        } else if kind == ResourceKind::Font {
            // A `<link rel=preload as=font>` of the same shape (URL, CORS mode, credentials) answers it;
            // a same-origin font also matches a same-origin no-CORS preload.
            let retry_same_origin = request.crossorigin.as_deref() == Some("anonymous")
                && request.effective_credentials() == pyro_net::Credentials::SameOrigin
                && self.doc(frame).is_some_and(|d| {
                    d.main_frame.origin != "null" && d.main_frame.origin == crate::loader::origin_of(&request.url)
                });
            let mut request = request;
            match self.claim_preload(frame, &request, completion) {
                Ok(cancel) => {
                    if let Some(cancel) = cancel { cancel.disarm(); }
                }
                Err(completion) if retry_same_origin => {
                    let saved = request.crossorigin.take();
                    match self.claim_preload(frame, &request, completion) {
                        Ok(cancel) => {
                            if let Some(cancel) = cancel { cancel.disarm(); }
                        }
                        Err(completion) => {
                            request.crossorigin = saved;
                            resource_loader.fetch(self, request, completion);
                        }
                    }
                }
                Err(completion) => resource_loader.fetch(self, request, completion),
            }
        } else {
            resource_loader.fetch(self, request, completion);
        }
    }

    /// pyro: the sub-resource bodies `page`'s documents' layouts fetched (their own fetches of
    /// CSS images, imported sheets and fonts), which a renderer of the page uses as they are.
    pub fn layout_bodies(&self, page: PageId) -> Option<std::sync::Arc<pyro_dom::layout::SubresourceBodies>> {
        self.page(page).map(|p| p.frames.layout_bodies.clone())
    }

    /// pyro: the frame and loader `client` ([`document_client`]) names in `page`, while that document
    /// is still its frame's.
    pub(crate) fn live_client_frame(&self, page: PageId, client: &str) -> Option<(FrameKey, LoaderId)> {
        let (frame_id, loader) = client.split_once('#')?;
        let p = self.page(page)?;
        let key = p.frames.key_of(frame_id)?;
        p.frames.with_frame(key, |f| (f.loader_id.0 == loader).then(|| (key, f.loader_id.clone()))).flatten()
    }

    /// pyro: whether `client` ([`document_client`]) names a document that is still its frame's
    /// in `page`.
    pub fn is_live_client(&self, page: PageId, client: &str) -> bool {
        let Some((frame_id, loader)) = client.split_once('#') else { return false };
        let Some(p) = self.page(page) else { return false };
        p.frames.key_of(frame_id).and_then(|key| p.frames.with_frame(key, |f| f.loader_id.0 == loader)).unwrap_or(false)
    }

    /// pyro: a body `frame`'s document fetched itself for `url` (a no-cors request with the
    /// defaults: an imported sheet, an `<object>`'s image) that its layout would otherwise fetch
    /// again: that document's alone ([`pyro_dom::layout::LayoutBodyKey`]), written with its URL
    /// after redirects, tainting and status once its checks passed.
    pub(crate) fn provide_layout_body(&self, frame: FrameKey, key: pyro_dom::layout::LayoutBodyKey, body: pyro_dom::layout::LayoutBody) {
        // Only for the document that is still the frame's (the key names it).
        let live = self.doc(frame).is_some_and(|d| document_client(&d.main_frame) == key.document());
        let Some(p) = self.page(frame.page).filter(|_| live) else { return };
        // A layout that asked first has its own fetch of the same request in flight: the document's
        // body completes that slot (the fetch's later answer finds it ready and writes nothing), so a
        // script that measures right after the document's load sees the layout with the body, not
        // one that still waits for a second request (an `@import` a frame's layout reached before
        // the import event did).
        if p.frames.layout_bodies.start(&key) || p.frames.layout_bodies.pending(&key) {
            p.frames.layout_bodies.finish(key, body);
        }
    }

    /// pyro: each document of `page` by its client: its list of available images and the URLs its
    /// elements requested as images (a capture asks about the document a request is for, a
    /// child frame's included, never the top document's).
    pub fn document_images(&self, page: PageId) -> std::collections::HashMap<String, DocumentImages> {
        let Some(p) = self.page(page) else { return Default::default() };
        p.frames
            .keys()
            .into_iter()
            .filter_map(|key| {
                let client = p.frames.with_frame(key, document_client)?;
                let available = p.frames.page_dom(key).map(|d| d.available_image_urls().into_iter().collect()).unwrap_or_default();
                let requested = self.doc(key).map(|d| d.images.urls().into_iter().collect()).unwrap_or_default();
                let loaded = p.frames.with_frame(key, |f| f.loaded).unwrap_or(false);
                Some((client, DocumentImages { available, requested, loaded }))
            })
            .collect()
    }



    /// The encoding `page`'s document was decoded with, the environment
    /// encoding of the style sheets it imports ([`Resource::render_body`]).
    pub fn document_encoding(&self, page: PageId) -> Option<String> {
        self.frame_document_encoding(page.into())
    }

    /// [`Browser::document_encoding`] of `frame`'s document.
    pub(crate) fn frame_document_encoding(&self, frame: FrameKey) -> Option<String> {
        let page_dom = self.doc(frame)?.main_frame.page_dom.clone()?;
        let dom = page_dom.dom.borrow();
        dom.document_data(page_dom.document()).ok().map(|d| d.charset.to_owned())
    }

    /// Creates a page in context `context`.
    pub fn create_page_in(&mut self, context: ContextId) -> Result<PageId, JsError> {
        if !self.contexts.iter().any(|c| c.id == context) {
            return Err(JsError::Type("no such browser context".into()));
        }
        let id = PageId(self.next() as u32);
        let frame = Frame {
            id: FrameId(format!("{:032X}", self.next())),
            parent: None,
            parent_key: None,
            owner: None,
            name: String::new(),
            names_by_origin: Default::default(),
            base_url: "about:blank".into(),
            sandbox: Default::default(),
            fullscreen_container: Default::default(),
            url: "about:blank".into(),
            loader_id: LoaderId(format!("{:032X}", self.next())),
            realms: Vec::new(),
            dom: None,
            document: None,
            page_dom: None,
            network_idle: NetworkIdle::default(),
            origin: "null".into(),
            opaque_origin: self.next(),
            dom_content_loaded: false,
            loaded: false,
            unreachable: None,
        };
        let nav = PageNav::new(id, frame.id.clone(), self.sched.clone(), self.observer.clone());
        let frames = FrameHost::new(self, id, context, frame.clone(), nav.clone());
        self.push_page(id, context, frame, frames, nav);
        self.navigate(
            id,
            NavigateOpts {
                post: None,
                url: "about:blank".into(),
                reason: NavigationReason::InitialFrameNavigation,
                cdp_request_id: None,
                referrer: None,
                referrer_policy: None,
                initiator_origin: None,
                initiator_document: None,
                initiator_csp: None,
                initiator_base_url: None,
                user_activated: None,
            },
        )?;
        Ok(id)
    }

    fn push_page(&mut self, id: PageId, context: ContextId, frame: Frame, frames: Rc<FrameHost>, nav: Rc<PageNav>) {
        let session_storage = frames.settings.borrow().session.clone();
        let viewport = frames.settings.borrow().viewport.clone();
        let init_scripts = self.contexts.iter().find(|c| c.id == context).unwrap().init_scripts.clone();
        frames.settings.borrow_mut().scripts = init_scripts.clone();
        // A popup made ahead (`create_page_with`) took its id earlier.
        let at = self.pages.partition_point(|p| p.id < id);
        self.pages.insert(at, Page {
            id,
            context,
            root_dirty: Cell::new(true),
            init_scripts,
            bindings: Vec::new(),
            frames,
            document: DocumentState {
                main_frame: frame,
                pending_loader: None,
                pending_frame_attributes: 0,
                lazy_navigation: false,
                unblocked_parent_load: false,
                pending_cancel: None,
                pending_script: None,
                pending_planned: None,
                pending_post_dropped: None,
                nav,
                load: None,
                stylesheets: Default::default(),
                images: Default::default(),
                preloads: Default::default(),
                speculation: Default::default(),
                refresh: Default::default(),
                _owner_pin: None,
                in_order_scripts: Default::default(),
                written_deferred: Default::default(),
                written_closed: false,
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
            },
            session_storage,
            popup: None,
            script_closable: false,
            opener_origin: None,
            popup_creator: None,
            popup_sandbox: None,
            top_credentials: None,
            user_agent_override: None,
            max_touch_points: 0,
            window_hidden: false,
            script_execution_disabled: false,
            bypass_csp: false,
            extra_http_headers: Default::default(),
            cache_disabled: false,
            bypass_service_worker: false,
            request_defaults: Default::default(),
            native_viewport: viewport.clone(),
            viewport,
            pending_resize: None,
            prerender: None,
            bfcache: Vec::new(),
            not_restored: std::collections::HashMap::new(),
        });
    }

    /// The popup page the opener's `window.open` made ahead (its ticket's
    /// prebuilt page, `PopupTicket::take_prebuilt`): it becomes a page of
    /// `context` with its initial about:blank document as it is now, which
    /// the opener may have scripted already. `None` when `prebuilt` is not
    /// such a page or the context is gone.
    pub fn create_page_with(&mut self, context: ContextId, prebuilt: Box<dyn std::any::Any>) -> Option<PageId> {
        let prebuilt = prebuilt.downcast::<frames::PrebuiltPopup>().ok()?;
        if !self.contexts.iter().any(|c| c.id == context) || prebuilt.host.context != context {
            return None;
        }
        let frames::PrebuiltPopup { id, host, nav, frame } = *prebuilt;
        self.push_page(id, context, frame, host, nav);
        let p = self.page_mut(id)?;
        let realms = p.frames.root.borrow().realms.clone();
        p.main_frame.realms = realms;
        p.main_frame.dom_content_loaded = true;
        p.main_frame.loaded = true;
        Some(id)
    }

    /// Reports the commit and load of `page`'s initial about:blank document
    /// as it is now (a popup's, made by `window.open`; CDP clients wait for a
    /// commit). False when the page shows another document. A `url` that matches about:blank
    /// with a query or fragment (`window.open("about:blank#foo")`) becomes the document's URL
    /// (HTML "URL and history update steps"), without a new document.
    pub fn popup_already_navigated(&self, id: PageId) -> bool {
        self.page(id).is_some_and(|p| {
            p.pending_loader.is_some()
                || !p.nav.is_initial_blank()
                || p.main_frame.page_dom.as_ref().is_some_and(|d| d.navigation_started() > 0)
        })
    }

    pub fn announce_initial_document(&mut self, id: PageId, url: &str) -> bool {
        let Some(p) = self.page(id) else { return false };
        // Still the popup's initial document when its opener wrote into it (`document.open()` clears
        // `is_initial_blank`, not `is_first_blank`): navigating it to about:blank would replace the
        // document the opener made (WPT coop-same-origin-allow-popups-document-write).
        if !p.nav.is_first_blank() || !matches_about_blank(url) {
            return false;
        }
        // (A document the opener opened took the opener's URL: only an untouched one is renamed.)
        let untouched = p.nav.is_initial_blank() && (p.main_frame.url == "about:blank" || p.main_frame.url == url);
        if url != "about:blank" && !untouched {
            return false;
        }
        if url != "about:blank" {
            p.nav.update_initial_blank_url(url);
            if let Some(p) = self.page_mut(id) {
                p.main_frame.url = url.to_owned();
            }
        }
        let Some(p) = self.page(id) else { return false };
        let (frame_id, loader_id) = (p.main_frame.id.clone(), p.main_frame.loader_id.clone());
        let timestamp = self.timestamp();
        self.emit(id, PageEvent::FrameNavigated {
            frame_id: frame_id.clone(),
            loader_id: loader_id.clone(),
            url: url.to_owned(),
            reason: NavigationReason::InitialFrameNavigation,
            cdp_request_id: None,
            timestamp,
            unreachable_url: None,
        });
        self.emit(id, PageEvent::FrameDomContentLoaded { frame_id: frame_id.clone(), loader_id: loader_id.clone(), timestamp });
        self.emit(id, PageEvent::FrameLoaded { frame_id, loader_id, timestamp });
        true
    }

    /// Initialize the browser chrome and viewport of a newly created top-level
    /// context even when the initiating script requested no opener handle.
    pub fn configure_popup(&mut self, page: PageId, opener: PageId, window_name: &str, features: pyro_webapi::window_features::WindowFeatures) {
        let Some(mut viewport) = self.page(opener).map(|p| frames::popup_viewport(&p.viewport)) else { return };
        let script_sizable = features.sizable;
        let chrome = frames::apply_window_features(&mut viewport, features);
        if let Some(p) = self.page_mut(page) {
            // The target name belongs to the new navigable independently of
            // whether it has an opener. Only "_blank" denotes an unnamed one.
            if !window_name.eq_ignore_ascii_case("_blank") {
                p.main_frame.name = window_name.to_owned();
            }
            let mut settings = p.frames.settings.borrow_mut();
            p.native_viewport = viewport.clone();
            settings.window_chrome = chrome;
            settings.script_sizable = script_sizable;
            settings.viewport = viewport.clone();
            if let Some(dom) = &p.main_frame.page_dom {
                dom.set_window_chrome(chrome.0, chrome.1, chrome.2);
                dom.set_script_sizable(script_sizable);
            }
        }
        self.sync_root(page);
        let _ = self.set_viewport(page, viewport);
    }

    /// Makes `page` (just created in the opener's context) the popup that
    /// `opener`'s document requested with `ticket` (`PageEvent::PopupRequested`).
    /// With a ticket the popup keeps its opener: its documents see the
    /// opener's window as `window.opener`, its about:blank documents take
    /// the opener's origin and base URL, it uses the session storage copied
    /// for it (the current about:blank document switches to it), gets the
    /// requested browsing context name, and the opener's object reaches its
    /// documents. Without one (`noopener`) only the context is shared.
    pub fn adopt_popup(&mut self, page: PageId, opener: PageId, ticket: Option<Rc<pyro_webapi::PopupTicket>>) {
        if let Some(p) = self.page_mut(page) {
            p.script_closable = true;
            p.popup_creator = Some(opener);
            if let Some(dom) = &p.main_frame.page_dom {
                dom.set_script_closable(true);
            }
        }
        // Opening a popup transfers top-level window focus away from the opener.
        if let Some(opener_host) = self.page(opener).map(|p| p.frames.clone()) {
            opener_host.set_window_focused(false);
        }
        let Some(ticket) = ticket else {
            // A `noopener` popup has no opener, but its local-scheme documents (a `blob:` URL it
            // navigates to, WPT coep-blob-popup `<a rel=noopener>`) still take the policy container of
            // the document that created it (HTML "create a new top-level traversable": the creator's
            // policy container; here the opener page's top-level document, as the creating frame is
            // not recorded without a ticket).
            let creator = self.page(opener).and_then(|p| p.main_frame.page_dom.clone());
            if let (Some(creator), Some(p)) = (creator, self.page(page)) {
                *p.frames.creator_csp.borrow_mut() = Some(pyro_webapi::csp::InheritedCsp::of(&creator));
            }
            return;
        };
        // `window.open("javascript:...")`: evaluate the script in the popup's initial about:blank
        // document in a queued navigation task once the popup page exists.
        if let Some(at) = self.popup_documents.iter().position(|(t, _)| t.upgrade().is_some_and(|t| Rc::ptr_eq(&t, &ticket))) {
            let (_, (realm, source)) = self.popup_documents.remove(at);
            let key = frames::FrameKey::from(page);
            self.scheduler().post(pyro_runtime::TaskSource::Navigation, move |b| {
                if b.doc(key).is_some_and(|d| d.nav.is_first_blank()) {
                    if let Ok(scope) = realm.scope() {
                        if let Some(html) = crate::frames::javascript_url_result(&scope, &source) {
                            drop(scope);
                            let _ = b.begin_javascript_result(key, html);
                        }
                    }
                }
            });
        }
        let opener_isolation = self.page(opener).and_then(|p| p.main_frame.page_dom.as_ref().map(|d| d.document_isolation())).unwrap_or(0);
        let opener_state = self.page(opener).map(|p| {
            let frame = &p.main_frame;
            (Rc::downgrade(&p.frames), (frame.origin.clone(), frame.opaque_origin, frame.base_url.clone()))
        });
        let local = self
            .page(page)
            .and_then(|p| self.contexts.iter().find(|c| c.id == p.context))
            .map(|c| c.local_storage.clone());
        let Some(p) = self.page_mut(page) else { return };
        if ticket.sandbox_bits() != 0 {
            p.popup_sandbox = Some(frames::Sandbox::from_bits(ticket.sandbox_bits()));
        }
        let session = ticket.session_storage();
        p.session_storage = session.clone();
        p.frames.settings.borrow_mut().session = session.clone();
        p.main_frame.name = ticket.name().to_owned();
        if let Some((frames, opener_main)) = opener_state {
            // The popup's creator is the document that called `window.open`, which may be a frame of
            // the opener page (a sandboxed child has an opaque origin of its own): a popup made in that
            // document's context (`FrameHost::prebuild_popup`, sharing its DOM store) already has its
            // origin, which later about:blank documents of the popup inherit. Otherwise the initial
            // about:blank document takes the opener page's.
            let prebuilt = frames.upgrade().is_some_and(|f| Rc::ptr_eq(&f.dom, &p.frames.dom))
                && p.main_frame.url == "about:blank";
            let origin = if prebuilt {
                (p.main_frame.origin.clone(), p.main_frame.opaque_origin, p.main_frame.base_url.clone())
            } else {
                opener_main
            };
            if let Some(opener_host) = frames.upgrade() {
                p.frames.cluster_group.set(opener_host.cluster_group.get());
                p.frames.share_origin_keying(&opener_host);
                // Cross-Origin-Opener-Policy: its initial about:blank document has its creator's
                // policy (a popup made ahead, `FrameHost::prebuild_popup`, already does).
                if !prebuilt {
                    p.frames.set_coop(opener_host.coop_for_popup(origin.0.clone()));
                }
            }
            *p.frames.opener.borrow_mut() = Some(frames);
            if let Some(child) = ticket.opener_child() {
                p.frames.opener_frame.set(Some(crate::frames::FrameKey { page: opener, child: Some(child) }));
            }
            *p.frames.popup.borrow_mut() = Some(ticket.clone());
            // The initial about:blank document is the opener's creation.
            if p.main_frame.url == "about:blank" && !prebuilt {
                p.main_frame.origin = origin.0.clone();
                p.main_frame.opaque_origin = origin.1;
                p.main_frame.base_url = origin.2.clone();
                for realm in &p.main_frame.realms {
                    realm.realm.set_origin(Some(origin.0.clone()));
                }
                if let Some(dom) = &p.main_frame.page_dom {
                    dom.set_document_isolation(opener_isolation);
                    if ticket.explicit_blank() {
                        dom.note_blank_requested();
                    }
                    let opener_key = p.frames.opener_frame.get().unwrap_or_else(|| crate::frames::FrameKey::from(opener));
                    if !p.main_frame.sandbox.opaque && origin.0 != "null" {
                        if let Some(creator) = p.frames.opener.borrow().as_ref().and_then(|w| w.upgrade()).and_then(|h| h.page_dom(opener_key)) {
                            dom.share_document_domain(&creator);
                        }
                    }
                    dom.set_origin_keyed(p.frames.origin_keyed(&p.main_frame.origin));
                    dom.set_window_agent_cluster(p.frames.cluster_group.get(), frames::agent_cluster_key(&p.frames, &p.main_frame, opener_isolation));
                    let coop_coep_isolated = dom.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone
                        && p.frames.coop_value() == crate::loader::CoopValue::SameOriginPlusCoep;
                    let secure = crate::window::frame_chain_secure(&p.frames, p.frames.page.into(), "about:blank");
                    p.frames.apply_document_isolation(
                        p.frames.page.into(),
                        dom,
                        opener_isolation,
                        coop_coep_isolated,
                        secure,
                        secure,
                    );
                    dom.set_base_url(&origin.2);
                    let site = pyro_net::Url::parse(&origin.0).ok().and_then(|url| pyro_net::cookies::partition_key(&url));
                    let context = if site.is_some() { pyro_net::cookies::SiteContext::SameSite } else { pyro_net::cookies::SiteContext::CrossSite };
                    dom.set_cookie_context(site, context);
                    let doc = dom.document();
                    let _ = dom.dom.borrow_mut().set_document_base_url(doc, Some(&origin.2));
                }
            }
            p.opener_origin = Some(origin);
        }
        if let Some(dom) = &p.main_frame.page_dom {
            if let Some(local) = local {
                dom.set_storage_namespaces(local, session);
            }
            ticket.attach_page(dom);
        }
        p.popup = Some(ticket.clone());
        // The popup's sandboxing flag set applies to the document it shows now as well: its
        // initial about:blank never commits, so `popup_sandbox` alone (read at a commit) would
        // leave it, and whatever its creator scripts into it, unsandboxed.
        if ticket.sandbox_bits() != 0 {
            self.apply_popup_sandbox_now(page, frames::Sandbox::from_bits(ticket.sandbox_bits()));
        }
        self.sync_root(page);
    }

    /// The popup sandboxing flag set of a popup page (HTML "rules for choosing a navigable": it
    /// does not depend on the popup having an opener).
    pub fn set_popup_sandbox_bits(&mut self, page: PageId, bits: u32) {
        if bits != 0 {
            self.apply_popup_sandbox_now(page, frames::Sandbox::from_bits(bits));
            self.sync_root(page);
        }
    }

    /// Records `flags` as popup `page`'s sandboxing flag set (taken by each document it commits)
    /// and applies them to the document it shows now: the frame's flags, the document's switches
    /// (scripts, popups, navigation, forms, storage access, `document.domain`) and, for the
    /// sandboxed origin flag, an opaque origin of its own.
    fn apply_popup_sandbox_now(&mut self, page: PageId, flags: frames::Sandbox) {
        let token = self.next();
        let Some(p) = self.page_mut(page) else { return };
        p.popup_sandbox = Some(flags);
        let cluster = p.frames.cluster_group.get();
        let frame = &mut p.main_frame;
        frame.sandbox = frames::Sandbox::from_bits(frame.sandbox.to_bits() | flags.to_bits());
        let was_opaque = frame.origin == "null";
        if flags.opaque && !was_opaque {
            frame.origin = "null".to_owned();
            frame.opaque_origin = token;
            for realm in &frame.realms {
                realm.realm.set_origin(Some("null".to_owned()));
            }
        }
        let sandbox = frame.sandbox;
        let (opaque, key) = (flags.opaque && !was_opaque, frames::frame_origin_key(frame));
        if let Some(dom) = &frame.page_dom {
            if sandbox.scripts_disabled {
                dom.set_scripting_disabled(true);
            }
            if sandbox.popups_blocked {
                dom.set_popups_sandboxed(true);
            }
            if sandbox.navigation_blocked {
                dom.set_navigation_sandboxed(true);
            }
            if sandbox.automatic_features_blocked {
                dom.set_automatic_features_sandboxed(true);
            }
            if sandbox.forms_blocked {
                dom.set_forms_sandboxed(true);
            }
            if sandbox.storage_access_blocked {
                dom.set_storage_access_sandboxed(true);
            }
            if sandbox.presentation_blocked {
                dom.set_presentation_sandboxed(true);
            }
            dom.set_document_domain_sandboxed(true);
            if opaque {
                dom.set_opaque_origin_token(token);
                dom.set_window_agent_cluster(cluster, key);
            }
        }
    }

    /// Whether the `window.open` that made popup `page` ran with a user activation (the popup's
    /// first navigation then may invoke a URL text directive).
    pub fn set_popup_user_gesture(&mut self, page: PageId, gesture: bool) {
        if let Some(p) = self.page(page) {
            p.nav.directive_gesture.set(Some(gesture));
        }
    }

    /// The page `page` opened as a popup with its opener kept, if any.
    pub fn popup_opener(&self, page: PageId) -> Option<PageId> {
        self.page(page)?.frames.opener.borrow().as_ref().and_then(std::rc::Weak::upgrade).map(|h| reported_page(&self.observer, h.page))
    }

    /// `pages` stays sorted by id: ids come from one increasing counter,
    /// pages are only appended at creation and removal keeps the order.
    fn page_index(&self, id: PageId) -> Option<usize> {
        debug_assert!(self.pages.windows(2).all(|w| w[0].id < w[1].id), "pages sorted by id");
        match self.pages.binary_search_by_key(&id, |p| p.id) {
            Ok(at) => Some(at),
            // Only a miss looks at the aliases, and none exist unless a prerender was activated.
            Err(_) if self.aliases.is_empty() => None,
            Err(_) => {
                let tab = self.aliases.iter().find(|(from, _)| *from == id)?.1;
                self.pages.binary_search_by_key(&tab, |p| p.id).ok()
            }
        }
    }

    pub fn page(&self, id: PageId) -> Option<&Page> {
        self.page_index(id).map(|i| &self.pages[i])
    }

    pub(crate) fn page_mut(&mut self, id: PageId) -> Option<&mut Page> {
        let index = self.page_index(id)?;
        let page = &mut self.pages[index];
        page.root_dirty.set(true);
        Some(page)
    }

    pub(crate) fn page_mut_untracked(&mut self, id: PageId) -> Option<&mut Page> {
        let index = self.page_index(id)?;
        Some(&mut self.pages[index])
    }

    /// Changes this page's navigator and native request defaults atomically.
    /// Persists across navigation and isolated worlds; sibling pages keep their defaults.
    /// An empty user agent uses the context default; `None` clears all overrides.
    pub fn set_user_agent_override(
        &mut self,
        page: PageId,
        value: Option<pyro_webapi::UserAgentOverride>,
    ) -> Result<(), JsError> {
        let state = self.page_mut(page).ok_or_else(|| JsError::Type("no such page".into()))?;
        let mut defaults = value
            .as_ref()
            .map(pyro_webapi::UserAgentOverride::request_defaults)
            .transpose()
            .map_err(|e| JsError::type_error(format!("invalid user agent request defaults: {e}")))?
            .unwrap_or_default();
        // The user agent override owns none of the page's other request options.
        state.apply_request_options(&mut defaults);
        if let Some(bindings) = &state.main_frame.page_dom {
            bindings
                .set_user_agent_override(value.clone())
                .map_err(|e| JsError::type_error(format!("invalid user agent request defaults: {e}")))?;
        }
        state.user_agent_override = value;
        state.request_defaults = defaults;
        self.refresh_frame_settings(page);
        Ok(())
    }

    /// The permissions and clipboard of `context`'s pages.
    pub fn context_services(&self, context: ContextId) -> Option<Rc<pyro_webapi::ContextServices>> {
        self.contexts.iter().find(|c| c.id == context).map(|c| c.services.clone())
    }

    /// URLs committed in `page`'s browsing context (sorted), for `:visited` link matching.
    pub fn visited_urls(&self, page: PageId) -> Vec<String> {
        let Some(ctx_id) = self.page(page).map(|p| p.context) else {
            return Vec::new();
        };
        let mut urls: Vec<String> = self
            .contexts
            .iter()
            .find(|c| c.id == ctx_id)
            .map(|c| c.visited_urls.iter().cloned().collect())
            .unwrap_or_default();
        urls.sort_unstable();
        urls
    }

    /// `navigator.maxTouchPoints` of this page's current and future
    /// documents (0: no touch input). Returns false if there is no such page.
    pub fn set_max_touch_points(&mut self, page: PageId, points: u32) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        state.max_touch_points = points;
        if let Some(bindings) = &state.main_frame.page_dom {
            bindings.set_max_touch_points(points);
        }
        self.refresh_frame_settings(page);
        true
    }

    /// Minimizes (`hidden`) or restores the page's window: every document of the page, frames included, gets
    /// `document.visibilityState` "hidden" and `visibilitychange` (or "visible" and the event again), and the
    /// documents the page commits while it is minimized start hidden. Returns false if there is no such page.
    pub fn set_window_hidden(&mut self, page: PageId, hidden: bool) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        if state.window_hidden == hidden {
            return true;
        }
        state.window_hidden = hidden;
        self.refresh_frame_settings(page);
        let Some(host) = self.page(page).map(|p| p.frames.clone()) else { return false };
        // The top document first, then its frames.
        fn collect(b: &Browser, host: &frames::FrameHost, key: FrameKey, out: &mut Vec<Rc<pyro_webapi::PageDom>>) {
            if let Some(dom) = b.doc(key).and_then(|d| d.main_frame.page_dom.clone()) {
                out.push(dom);
            }
            for child in host.child_keys(key) {
                collect(b, host, child, out);
            }
        }
        let mut documents = Vec::new();
        collect(self, &host, page.into(), &mut documents);
        for dom in documents {
            pyro_webapi::lifecycle::set_window_hidden(&dom, hidden);
        }
        true
    }

    /// Whether this page's documents run script (`Emulation.setScriptExecutionDisabled`).
    /// Applies from the next document the page or one of its frames commits:
    /// its script elements, event handlers, timers and `javascript:` URLs do
    /// not run, `<noscript>` is markup, and meta refresh still works, as in
    /// Chrome with JavaScript off. Script evaluated over the protocol still
    /// runs. Returns false if there is no such page.
    pub fn set_script_execution_disabled(&mut self, page: PageId, disabled: bool) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        state.script_execution_disabled = disabled;
        true
    }

    /// Whether this page's documents ignore their Content-Security-Policy
    /// (`Page.setBypassCSP`). Applies from the next document the page or one
    /// of its frames commits; the document already loaded keeps what it had,
    /// as in Chrome. A bypassing document records no policy, header or
    /// `<meta>` (`pyro_dom::Dom::set_csp_bypassed`): nothing is enforced or
    /// reported, and nonces are not hidden. Returns false if there is no such
    /// page.
    pub fn set_bypass_csp(&mut self, page: PageId, enabled: bool) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        state.bypass_csp = enabled;
        true
    }

    /// Replaces this page's extra request headers (an empty map clears them).
    /// They apply to the page's document, subresource, fetch and XHR requests
    /// over context-wide settings, persist across navigation, and do not
    /// affect sibling pages. Returns false if there is no such page.
    pub fn set_extra_http_headers(&mut self, page: PageId, headers: pyro_net::http::HeaderMap) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        if let Some(bindings) = &state.main_frame.page_dom {
            bindings.set_extra_http_headers(headers.clone());
        }
        state.request_defaults.extra_headers = headers.clone();
        state.extra_http_headers = headers;
        self.refresh_frame_settings(page);
        true
    }

    /// Bypasses the HTTP cache for this page's requests (document,
    /// subresources, fetch, XHR) while `disabled`: no lookup or store, plus
    /// no-cache request headers. Sibling pages keep using the context cache.
    /// Persists across navigation. Returns false if there is no such page.
    pub fn set_cache_disabled(&mut self, page: PageId, disabled: bool) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        if let Some(bindings) = &state.main_frame.page_dom {
            bindings.set_cache_disabled(disabled);
        }
        state.cache_disabled = disabled;
        state.request_defaults.cache_disabled = disabled;
        self.refresh_frame_settings(page);
        true
    }

    /// Makes this page's fetch/XHR skip the controlling service worker
    /// (`Network.setBypassServiceWorker`), in all its frames and across
    /// navigation. Returns false if there is no such page.
    pub fn set_bypass_service_worker(&mut self, page: PageId, bypass: bool) -> bool {
        let Some(state) = self.page_mut(page) else { return false };
        if let Some(bindings) = &state.main_frame.page_dom {
            bindings.set_bypass_service_worker(bypass);
        }
        state.bypass_service_worker = bypass;
        self.refresh_frame_settings(page);
        true
    }

    /// Installs a profile script in existing and future pages of one context.
    pub fn add_context_init_script(&mut self, context: ContextId, script: InitScript) -> bool {
        let Some(state) = self.contexts.iter_mut().find(|c| c.id == context) else { return false };
        state.init_scripts.push(script.clone());
        for page in self.pages.iter_mut().filter(|p| p.context == context) {
            page.init_scripts.push(script.clone());
            page.frames.settings.borrow_mut().scripts = page.init_scripts.clone();
        }
        true
    }

    pub fn add_init_script(&mut self, page: PageId, script: InitScript) -> bool {
        match self.page_mut(page) {
            Some(p) => {
                p.init_scripts.push(script);
                p.frames.settings.borrow_mut().scripts = p.init_scripts.clone();
                true
            }
            None => false,
        }
    }

    /// Adds `binding` to the page's future realms and defines it in its
    /// live ones it applies to. A binding of the same name and world is
    /// replaced. False if there is no such page.
    pub fn add_binding(&mut self, page: PageId, binding: Binding) -> bool {
        let Some(p) = self.page_mut(page) else { return false };
        p.bindings.retain(|b| *b != binding);
        p.bindings.push(binding.clone());
        p.frames.settings.borrow_mut().bindings = p.bindings.clone();
        for realm in self.page_realms(page) {
            if binding.applies_to(realm.world.as_deref()) {
                if let Ok(scope) = realm.realm.scope() {
                    if let Err(e) = scope.install_binding(&binding.name) {
                        scope.report_exception(&e);
                    }
                }
            }
        }
        true
    }

    /// Removes every binding named `name` from the page and deletes the
    /// global from its live realms. False if the page has no such binding.
    pub fn remove_binding(&mut self, page: PageId, name: &str) -> bool {
        let Some(p) = self.page_mut(page) else { return false };
        let before = p.bindings.len();
        p.bindings.retain(|b| b.name != name);
        if before == p.bindings.len() {
            return false;
        }
        p.frames.settings.borrow_mut().bindings = p.bindings.clone();
        // A deferred realm defines nothing yet (`add_binding` makes it to
        // define one): nothing to delete, and not worth making it for.
        for realm in self.page_realms(page).iter().filter(|r| !r.realm.is_deferred()) {
            if let Ok(scope) = realm.realm.scope() {
                let _ = scope.global().delete(name);
            }
        }
        true
    }

    /// Every live realm of every frame of `page`.
    fn page_realms(&self, page: PageId) -> Vec<FrameRealm> {
        self.frames(page).iter().filter_map(|info| self.frame(page, &info.id)).flat_map(|f| f.realms).collect()
    }

    pub fn remove_init_script(&mut self, page: PageId, id: &str) -> bool {
        match self.page_mut(page) {
            Some(p) => {
                let before = p.init_scripts.len();
                p.init_scripts.retain(|s| s.id != id);
                p.frames.settings.borrow_mut().scripts = p.init_scripts.clone();
                before != p.init_scripts.len()
            }
            None => false,
        }
    }

    /// Starts a navigation, replacing the current history entry when `replace`
    /// is true (`location.replace`).
    pub fn navigate_with_history(
        &mut self,
        page: PageId,
        opts: NavigateOpts,
        replace: bool,
    ) -> Result<LoaderId, JsError> {
        let history = if replace { HistoryHandling::Replace } else { HistoryHandling::Push };
        self.navigate_with_handling(page, opts, history)
    }

    /// Starts a navigation with explicit history handling. The handling belongs
    /// to this request, including while its document is being fetched.
    pub fn navigate_with_handling(
        &mut self,
        page: PageId,
        opts: NavigateOpts,
        history: HistoryHandling,
    ) -> Result<LoaderId, JsError> {
        self.navigate_frame_with_handling(page.into(), opts, history)
    }

    pub(crate) fn navigate_frame_with_handling(
        &mut self,
        page: FrameKey,
        mut opts: NavigateOpts,
        history: HistoryHandling,
    ) -> Result<LoaderId, JsError> {
        // A tab a prerender was activated in is named by its old id from outside: the documents
        // it shows are the prerender's (`prerender.rs`).
        let page = self.canonical_key(page);
        if !matches!(opts.reason, NavigationReason::AddressBar | NavigationReason::History)
            && !matches!(history, HistoryHandling::Traverse)
        {
            if let Some(pending) = self.doc(page).and_then(|d| {
                d.nav.has_pending_traversal().then(|| d.pending_loader().cloned()).flatten()
            }) {
                return Ok(pending);
            }
        }
        // A prerender's own navigations stay within its initiator's origin until activation.
        if let Some(result) = self.prerender_gate(page, &opts, history) {
            return result;
        }
        // HTML "navigate to a javascript: URL": when a popup or frame is navigated to `javascript:`
        // via `Browser::navigate` (e.g. `popup.location.href = "javascript:..."` or
        // `window.open("javascript:...", existing_name)`), check same-origin-domain and queue the
        // script on the target navigable.
        if crate::bindings::javascript_url_source(&opts.url).is_some() {
            let initiator_dom = opts.initiator_document.and_then(|id| self.page_dom_by_id(id));
            let target_dom = self.doc(page).and_then(|d| d.main_frame.page_dom.clone());
            let same_origin = match (&initiator_dom, &target_dom) {
                (Some(init), Some(target)) => {
                    if (init.document_isolation() != 0) != (target.document_isolation() != 0) {
                        false
                    } else if init.origin_keyed() || target.origin_keyed() {
                        init.origin_key() == target.origin_key()
                    } else {
                        match (init.document_domain(), target.document_domain()) {
                            (Some(da), Some(db)) => {
                                let sa = init.origin_key();
                                let sb = target.origin_key();
                                sa.split_once("://").map(|(s, _)| s).is_some_and(|s| sb.split_once("://").map(|(s2, _)| s2) == Some(s))
                                    && da == db
                            }
                            (None, None) => init.origin_key() == target.origin_key(),
                            _ => false,
                        }
                    }
                }
                (None, _) => match &opts.initiator_origin {
                    Some(orig) => {
                        orig != "null" && self.doc(page).is_some_and(|d| d.main_frame.origin == *orig)
                    }
                    None => true,
                },
                (Some(_), None) => opts.initiator_origin.as_deref().is_some_and(|orig| {
                    orig != "null" && self.doc(page).is_some_and(|d| d.main_frame.origin == orig)
                }),
            };
            if same_origin {
                let initiator = initiator_dom.as_ref().map(pyro_webapi::csp::NavigationInitiator::of);
                if let Some(doc) = self.doc(page) {
                    doc.nav.run_javascript_url(&opts.url, initiator);
                }
            }
            return Ok(LoaderId(format!("{:032X}", self.next())));
        }
        // Upgrade Insecure Requests §3.2: upgrade `http:` top-level navigations when the target
        // or initiator document enforces `upgrade-insecure-requests` on the same host.
        if page.child.is_none()
            && opts.initiator_document.is_some()
            && opts.reason != NavigationReason::History
            && !matches!(history, HistoryHandling::Traverse)
        {
            if let Ok(mut parsed) = url::Url::parse(&opts.url) {
                if parsed.scheme() == "http" {
                    let target_host = parsed.host_str().map(str::to_owned);
                    let matches_upgrade_doc = |dom: &pyro_webapi::PageDom| {
                        dom.insecure_policy().upgrade
                            && url::Url::parse(&dom.document_url())
                                .ok()
                                .and_then(|u| u.host_str().map(str::to_owned))
                                == target_host
                    };
                    let target_upgrades = self
                        .doc(page)
                        .and_then(|d| d.main_frame.page_dom.clone())
                        .is_some_and(|dom| matches_upgrade_doc(&dom));
                    let initiator_upgrades = !target_upgrades
                        && opts.initiator_document.is_some_and(|init_id| {
                            self.pages.iter().any(|p| {
                                p.frames.keys().into_iter().any(|k| {
                                    p.frames.page_dom(k).is_some_and(|dom| dom.id() == init_id && matches_upgrade_doc(&dom))
                                })
                            })
                        });
                    if target_upgrades || initiator_upgrades {
                        let _ = parsed.set_scheme("https");
                        opts.url = parsed.into();
                    }
                }
            }
        }
        // HTML "navigate" ("checking if unloading is canceled"): the document being left and the
        // documents of its descendant frames are asked first, in tree order (`beforeunload` at
        // their Windows). The navigation goes on whatever their listeners answer
        // (`pyro_webapi::lifecycle::before_unload`).
        let own = self.doc(page).and_then(|doc| doc.main_frame.page_dom.clone());
        let descendants = self.page(page.page).map(|p| p.frames.subtree_documents(page)).unwrap_or_default();
        let leaving: Vec<Rc<pyro_webapi::PageDom>> = own
            .iter()
            .cloned()
            .chain(descendants.into_iter().filter(|d| !own.as_ref().is_some_and(|own| Rc::ptr_eq(own, d))))
            .collect();
        for document in &leaving {
            document.enter_ignore_opens_during_unload();
        }
        for document in &leaving {
            // A script navigation fired the document's own `beforeunload` when it was asked for
            // (`PageNav::navigate_from`).
            if !document.take_before_unload_fired() {
                pyro_webapi::lifecycle::before_unload(document);
            }
        }
        for document in &leaving {
            document.leave_ignore_opens_during_unload();
        }
        self.cancel_lazy_frame(page);
        // A speculation-rules prerender of this URL, made by this tab's document (or by the tab's
        // opener), is activated instead of fetching (`prerender.rs`). One `is_empty` test when
        // the browser has none.
        if let Some(loader) = self.try_activate_prerender(page, &opts, history) {
            return Ok(loader);
        }
        // The container policy (`fullscreen`) is taken as the navigation begins: an `allowfullscreen`
        // set while the response is on its way applies to the next navigation, not this one.
        // (The document now shown keeps the policy it was made with.)
        let container = self.doc(page).and_then(|d| d.main_frame.owner).and_then(|owner| {
            let host = self.page(page.page).map(|p| p.frames.clone())?;
            // The container document's origin from its frame: an about:blank/srcdoc parent's
            // inherited one.
            let parent_origin = host.frame(host.parent_key(page)).map(|f| f.origin).filter(|o| o != "null");
            let dom = host.dom.borrow();
            Some(frames::fullscreen_container(&dom, owner, parent_origin.as_deref()))
        });
        if let (Some(container), Some(mut state)) = (container, self.doc_mut(page)) {
            state.main_frame.fullscreen_container = container;
        }
        // "The navigation must be a replace" when it leaves the initial
        // about:blank document, decided as it starts: a document.open()
        // before it commits does not make it a push.
        let history = match history {
            HistoryHandling::Push if self.doc(page).is_some_and(|doc| doc.nav.is_initial_blank()) => {
                HistoryHandling::Replace
            }
            history => history,
        };
        // Reloading an error document (its URL is Chrome's error page)
        // fetches the URL it could not reach, as Chrome does.
        if opts.url == ERROR_DOCUMENT_URL {
            if let Some(unreachable) = self.doc(page).and_then(|doc| doc.main_frame.unreachable.clone()) {
                opts.url = unreachable.url;
            }
        }
        // `about:srcdoc` is the iframe's `srcdoc`, never fetched: navigating
        // to it (a srcdoc document's `location.reload()`) loads it again.
        let saved_srcdoc = self.traverse_local_srcdoc.remove(&page).filter(|_| history == HistoryHandling::Traverse);
        // In a non-srcdoc navigable (e.g. top-level / popup), `about:srcdoc`
        // cannot be navigated directly and commits an error page.
        let is_srcdoc_url = matches_about_srcdoc(&opts.url);
        if is_srcdoc_url {
            if matches!(history, HistoryHandling::Reload | HistoryHandling::Traverse) {
                let saved = saved_srcdoc.or_else(|| self.doc(page).and_then(|d| d.nav.current_srcdoc_data()));
                let target = match (self.doc(page).map(|d| d.main_frame.id.clone()), saved) {
                    (Some(fid), Some(html)) => Some((fid, html)),
                    _ => self.srcdoc_of(page),
                };
                if let Some((frame_id, html)) = target {
                    self.cancel_pending_document(page);
                    let referrer = opts.referrer.clone().unwrap_or_default();
                    return self.begin_srcdoc(
                        page,
                        frame_id,
                        opts.url,
                        html,
                        referrer,
                        opts.initiator_base_url,
                        opts.referrer_policy,
                        opts.initiator_csp,
                        opts.reason,
                        history,
                    );
                }
            }
            let loader_id = LoaderId(format!("{:032X}", self.next()));
            self.cancel_pending_document(page);
            self.commit_error_document(
                page,
                opts,
                loader_id.clone(),
                "about:srcdoc cannot be navigated directly".into(),
                history,
            );
            return Ok(loader_id);
        }
        let loader_id = LoaderId(format!("{:032X}", self.next()));
        // Invalidate the previous fetch even for blank or failed navigation.
        if page.child.is_some()
            && self.doc(page).is_some_and(|d| d.nav.is_initial_blank() && d.pending_loader.is_some())
        {
            if let Some(mut d) = self.doc_mut(page) {
                d.unblocked_parent_load = true;
            }
            if let Some(parent) = self
                .page(page.page)
                .and_then(|p| p.frames.frame(page))
                .and_then(|f| f.parent)
                .and_then(|id| self.page(page.page).and_then(|p| p.frames.key(&id)))
            {
                self.scheduler().post(pyro_runtime::TaskSource::Navigation, move |b| b.maybe_fire_load(parent));
            }
        }
        self.cancel_pending_document(page);
        if page.child.is_none()
            && opts.url.starts_with("data:")
            && opts.cdp_request_id.is_none()
            && !matches!(opts.reason, NavigationReason::AddressBar | NavigationReason::History)
        {
            self.navigation_failed(page, &opts, loader_id.clone(), "Not allowed to navigate top frame to data URL".into());
            self.close_blocked_popup(page);
            return Ok(loader_id);
        }
        let frame_id = self.doc(page).ok_or(JsError::Type("no such page".into()))?.main_frame.id.clone();
        self.emit(
            page.page,
            PageEvent::FrameNavigate {
                frame_id: frame_id.clone(),
                loader_id: loader_id.clone(),
                url: opts.url.clone(),
                reason: opts.reason,
                cdp_request_id: opts.cdp_request_id,
            },
        );
        // HTML "matches about:blank": `about:blank` with any query or fragment commits a blank
        // document of that URL (`about:blank?foo`), as `about:blank` does.
        let blank = matches_about_blank(&opts.url);
        if !blank && self.loader_for(page).is_some() {
            self.start_document_fetch(page, opts, loader_id.clone(), history)?;
            // The response arrives on a later task: build the realm the commit
            // will need while this thread would otherwise wait for it, unless
            // top-level main-world realms are deferred (no scripts or bindings).
            let needs_eager_realm = page.child.is_some()
                || self.page(page.page).is_some_and(|p| {
                    p.main_frame.realms.iter().any(|r| r.world.is_none() && !r.realm.is_deferred())
                        || p.bindings.iter().any(|b| b.applies_to(None))
                        || p.init_scripts.iter().any(|s| s.world.is_none() && !s.source.trim().is_empty())
                });
            if needs_eager_realm {
                let _ = self.prepare_spare_realm();
            }
            return Ok(loader_id);
        }
        if !blank {
            let error = "net::ERR_NOT_IMPLEMENTED (no resource loader configured)".to_string();
            self.navigation_failed(page, &opts, loader_id, error);
            return Err(JsError::Unsupported(&"navigation to non-blank URLs"));
        }
        // CSP Embedded Enforcement: an about:blank document accepts its frame's required policy (a
        // local scheme): it enforces it and keeps it for its own frames.
        let requirement = csp_embedded::requirement(self, page, &opts.url);
        let required_csp = requirement.map(|r| r.policy);
        self.prepare_required_csp(page, required_csp.clone(), None);
        let required_dp = self.document_policy_requirement(page);
        if let Some(mut p) = self.doc_mut(page) {
            p.committing_required_document_policy = required_dp;
        }
        // HTML "determining navigation params policy container": the embedder policy (HTML § 7.1.4) of
        // an about:blank document is its creator's (a parent frame's, a popup's opener's) or, for a
        // top-level document that navigated itself, the one it leaves.
        // The same container's CSP list goes with it (below): about:blank has its initiator's policies
        // (or, reloaded, its own), not none.
        // (A reload's own policies are read now, before the commit replaces the document.)
        let inherited_csp = match self.reload_csp(page, history, &opts.url) {
            Some(own) => Some(own),
            None => self.navigation_csp(page, &opts, &opts.url),
        };
        let embedder = match &inherited_csp {
            Some(i) => Some((i.embedder_policy, i.embedder_reporting.clone())),
            None if page.child.is_none()
                && opts.cdp_request_id.is_none()
                && !matches!(opts.reason, NavigationReason::AddressBar | NavigationReason::History) =>
            {
                self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|dom| (dom.embedder_policy(), dom.embedder_reporting())))
            }
            None => None,
        };
        if page.child.is_some()
            && embedder.as_ref().is_some_and(|(policy, _)| *policy == pyro_net::EmbedderPolicy::UnsafeNone)
            && self.embedder_policy_blocks_parent(
                page,
                &opts.url,
                self.doc(page).is_some_and(|d| d.main_frame.fullscreen_container.credentialless),
            )
        {
            self.commit_error_document(page, opts, loader_id.clone(), crate::loader::BLOCKED_BY_RESPONSE.into(), history);
            return Ok(loader_id);
        }
        // The cross-origin opener policy the new document has, asked before the commit replaces the
        // document that has the current one.
        let coop_blank = if page.child.is_none() {
            let initial_blank = self.page(page.page).map(|p| p.frames.clone()).is_some_and(|h| h.coop_initial_blank_now());
            self.blank_initiator
                .take_if(|(target, _)| *target == page)
                .map(|(_, initiator)| (self.coop_of_blank_navigation(initiator), initial_blank))
                .or_else(|| {
                    self.page(page.page)
                        .and_then(|p| p.frames.popup.borrow().clone())
                        .and_then(|ticket| ticket.take_navigator_coop(&opts.url))
                        .and_then(|boxed| boxed.downcast::<crate::loader::CoopResponse>().ok())
                        .map(|resp| (*resp, initial_blank))
                })
        } else {
            self.blank_initiator.take_if(|(target, _)| *target == page);
            None
        };
        let isolation = self.creator_isolation(page).unwrap_or(0);
        self.isolation_next = Some((page, isolation));
        self.commit_document(page, &opts, loader_id.clone(), "null", history, None)?;
        let blank_policy = opts
            .referrer_policy
            .or_else(|| crate::loader::parent_referrer_policy(self, page));
        if let Some(d) = self.doc(page) {
            if let Some(dom) = d.main_frame.page_dom.clone() {
                dom.set_document_referrer(
                    opts.referrer.as_deref(),
                    opts.referrer_policy.unwrap_or(pyro_net::ReferrerPolicy::StrictOriginWhenCrossOrigin),
                    blank_policy,
                );
            }
            if !matches!(history, HistoryHandling::Traverse) {
                d.nav.set_current_local_referrer_policy(blank_policy);
            }
        }
        if opts.referrer_policy.is_some() {
            if let Some(p) = self.doc(page) {
                p.nav.set_current_local_referrer_policy(opts.referrer_policy);
            }
        }
        if let Some((response, initial_blank)) = coop_blank {
            self.commit_blank_coop(page, response, initial_blank);
        }
        if let Some((policy, reporting)) = embedder {
            if let Some(dom) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) {
                dom.set_embedder_policy(policy);
                dom.set_embedder_reporting(reporting);
            }
        }
        if let (Some(p), Some(dom)) = (self.page(page.page), self.doc(page).and_then(|d| d.main_frame.page_dom.clone())) {
            let coop_coep_isolated = dom.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone
                && p.frames.coop_value() == crate::loader::CoopValue::SameOriginPlusCoep;
            let secure = crate::window::frame_chain_secure(&p.frames, page, &opts.url);
            p.frames.apply_document_isolation(page, &dom, isolation, coop_coep_isolated, secure, secure);
        }
        // CSP3 § 4.2.1 "initialize a Document's CSP list": the new empty document's policies are a copy
        // of its policy container's (a page that bypasses CSP records none).
        if let Some(inherited) = inherited_csp.filter(|_| !self.page(page.page).is_some_and(|p| p.bypass_csp)) {
            if let Some(dom) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) {
                inherited.apply(&dom);
            }
        }
        if let Some(policy) = &required_csp {
            csp_embedded::enforce_on_document(self, page, policy);
        }
        // Connection-Allowlist embedded enforcement: the same for the frame's `connectionallowlist`.
        if let Some(required) = ca_embedded::requirement(self, page) {
            ca_embedded::enforce_on_blank(self, page, &required);
        }
        self.finish_blank_document(page);
        Ok(loader_id)
    }

    /// Document Policy: effective required policy for a child frame navigation (`iframe.policy` merged
    /// with the parent document's `required_document_policy`).
    pub(crate) fn document_policy_requirement(&self, key: frames::FrameKey) -> Option<String> {
        key.child?;
        let host = self.page(key.page)?.frames.clone();
        let (owner, parent) = {
            let doc = self.doc(key)?;
            (doc.main_frame.owner, doc.main_frame.parent.clone())
        };
        let parent_required = parent
            .and_then(|id| host.key(&id))
            .and_then(|parent| self.doc(parent))
            .and_then(|d| d.required_document_policy.clone());
        let attribute = owner.and_then(|owner| {
            let dom = host.dom.borrow();
            let el = dom.element(owner).ok()?;
            if !el.is_html() || &*el.name.local != "iframe" {
                return None;
            }
            el.attr("policy").map(str::to_owned)
        });
        pyro_webapi::document_policy::merge_required_policy(attribute.as_deref(), parent_required.as_deref())
    }

    /// Starts an ordinary navigation, adding a session-history entry on commit.
    pub(crate) fn page_dom_by_id(&self, id: u64) -> Option<Rc<pyro_webapi::PageDom>> {
        self.pages.iter().find_map(|p| {
            p.main_frame
                .page_dom
                .as_ref()
                .filter(|d| d.id() == id)
                .cloned()
                .or_else(|| {
                    p.frames.children.borrow().values().find_map(|c| {
                        c.main_frame.page_dom.as_ref().filter(|d| d.id() == id).cloned()
                    })
                })
        })
    }

    pub fn navigate(&mut self, page: PageId, opts: NavigateOpts) -> Result<LoaderId, JsError> {
        self.navigate_with_history(page, opts, false)
    }

    /// HTML `pageswap` at the active document of `frame`, which a cross-document navigation to
    /// `url` (of origin `origin`) is about to replace. Its activation is null for a navigation to
    /// another origin or one that went through a cross-origin redirect (`cross_redirect`); an
    /// about:blank or srcdoc document takes its creator's origin, as the one it replaces did.
    ///
    /// A same-origin push, replace or traversal (no reload) away from a revealed document that opts
    /// in with `@view-transition` also starts the outbound view transition (css-view-transitions-2):
    /// the event carries it, and the old state it captured is returned for the new document.
    /// (The prerender activation path calls this too, under the same rules, and hands the returned
    /// state to the activated document: `Browser::try_activate_prerender`.)
    fn fire_page_swap(
        &mut self, frame: FrameKey, url: &str, history: HistoryHandling, origin: &str, cross_redirect: bool,
        vt_blocked: bool,
    ) -> Option<pyro_webapi::lifecycle::Outbound> {
        if self.pageswap_fired.take() == Some(frame) {
            return None;
        }
        let (dom, old_origin, old_url, realm) = self.doc(frame).and_then(|d| {
            Some((d.main_frame.page_dom.clone()?, d.main_frame.origin.clone(), d.main_frame.url.clone(), d.main_frame.main_realm().cloned()?))
        })?;
        let local = matches_about_blank(url) || matches_about_srcdoc(url);
        let same_origin = navigation_same_origin(url, &old_origin, origin, cross_redirect);
        let ty = match history {
            HistoryHandling::Push => "push",
            HistoryHandling::Replace => "replace",
            HistoryHandling::Traverse => "traverse",
            HistoryHandling::Reload => "reload",
        };
        // (A document that replaces its own about:blank or a reload keeps no old state to show.)
        // Only along a chain that is proven same-origin and stays in the browsing context group
        // (`vt_blocked`). A cross-origin iframe may still run its own same-origin cross-document
        // view transition (`root-element-transition-iframe-cross-origin.sub.html`).
        let transitions = same_origin && !local && history != HistoryHandling::Reload && !vt_blocked;
        if realm.is_deferred() {
            let no_inline = !dom.dom.borrow().has_pending_inline_handlers();
            let no_listener = dom.window_target().is_none_or(|w| !dom.dom.borrow().has_listeners(w));
            let no_vt = !transitions || pyro_webapi::view_transition::outbound_types(&dom).is_none();
            if no_inline && no_listener && no_vt {
                return None;
            }
        }
        let scope = if transitions { realm.scope().ok() } else { None };
        if same_origin && !local {
            dom.set_navigation_state(
                Some((Some(old_url.clone()), Some(old_url), Some(url.to_owned()))),
                None,
            );
        }
        let outbound = pyro_webapi::lifecycle::page_swap(
            &dom,
            scope.as_ref().filter(|_| transitions),
            transitions.then_some(old_origin.as_str()),
            || {
                if !same_origin {
                    return None;
                }
                let scope = realm.scope().ok()?;
                window::navigation_activation(&scope, ty, url)
            },
            || {
                if let Ok(scope) = realm.scope() {
                    window::flush_frame_callbacks(&scope, self);
                }
            },
        );
        if same_origin && !local {
            dom.clear_navigation_state();
        }
        outbound
    }

    /// HTML "unload a document and its descendants" for the active document
    /// Runs the `unload` step on `frame` and its descendant frames' documents:
    /// `frame`'s own document first, then its descendant frames' documents
    /// (`pyro_webapi::lifecycle::unload`). Returns `(start, end)` of `frame`'s
    /// own document unload (for Navigation Timing `unloadEventStart`/`End`).
    fn unload_documents(&mut self, frame: FrameKey) -> Option<(Instant, Instant)> {
        self.unload_documents_inner(frame, false)
    }

    fn unload_documents_inner(&mut self, frame: FrameKey, skip_own_pagehide: bool) -> Option<(Instant, Instant)> {
        let host = self.page(frame.page).map(|p| p.frames.clone())?;
        let own_dom = self.doc(frame).and_then(|d| d.main_frame.page_dom.clone());
        fn collect(b: &Browser, host: &frames::FrameHost, key: FrameKey, out: &mut Vec<Rc<pyro_webapi::PageDom>>) {
            if let Some(dom) = b.doc(key).and_then(|d| d.main_frame.page_dom.clone()) {
                out.push(dom);
            }
            for child in host.child_keys(key) {
                collect(b, host, child, out);
            }
        }
        let mut documents = Vec::new();
        collect(self, &host, frame, &mut documents);
        for dom in &documents {
            dom.enter_ignore_opens_during_unload();
        }
        let mut own_span = None;
        for dom in &documents {
            let is_own = own_dom.as_ref().is_some_and(|own| Rc::ptr_eq(dom, own));
            let start = is_own.then(clock::now);
            if is_own && skip_own_pagehide {
                pyro_webapi::lifecycle::unload_after_bfcache_pagehide(dom);
            } else {
                pyro_webapi::lifecycle::unload(dom);
            }
            if let Some(s) = start {
                own_span = Some((s, clock::now()));
            }
        }
        for dom in &documents {
            dom.leave_ignore_opens_during_unload();
        }
        own_span
    }

    /// Replaces the frame's realms with fresh ones for the new document, runs
    /// init scripts, then emits `FrameNavigated`. `unreachable`: the document
    /// is the error document of that failed navigation, whose URL its
    /// session history entry keeps (Chrome's, which a reload or a traversal
    /// fetches again).
    pub(crate) fn commit_document(
        &mut self,
        page: FrameKey,
        opts: &NavigateOpts,
        loader_id: LoaderId,
        origin: &str,
        history: HistoryHandling,
        unreachable: Option<NavigationError>,
    ) -> Result<(), JsError> {
        // CSP Embedded Enforcement: the requirement of this commit, taken before anything can fail
        // or run script (a navigation `unload` starts sets its own).
        let required_csp = self.doc_mut(page).and_then(|mut p| p.committing_required_csp.take());
        let required_dp = self.doc_mut(page).and_then(|mut p| p.committing_required_document_policy.take());
        let csp_sandbox = self.doc_mut(page).and_then(|mut p| p.committing_csp_sandbox.take());
        let plugin_opaque = self.doc_mut(page).is_some_and(|mut p| std::mem::take(&mut p.committing_opaque_plugin));
        let queued_sandbox = self.doc_mut(page).and_then(|mut p| p.committing_sandbox.take());
        // `pageswap` at the document being replaced, then it (and its frames) unloads.
        let cross_redirect = self.cross_origin_redirect_next.take() == Some(page);
        let vt_blocked = self.view_transition_blocked_next.take() == Some(page) || cross_redirect;
        let old_isolation = self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|d| d.document_isolation()));
        let outbound = self.fire_page_swap(page, &opts.url, history, origin, cross_redirect, vt_blocked);
        let same_origin_dest = (unreachable.is_none() && origin != "null")
            && self.doc(page).is_some_and(|d| d.main_frame.origin == origin);
        if let Some(d) = self.doc(page) {
            d.nav.set_navigation_destination_url(same_origin_dest.then(|| opts.url.clone()));
        }
        if history == HistoryHandling::Reload {
            if let Some(d) = self.doc(page) {
                d.nav.persist_scroll();
            }
        }
        let mut bfcache_park: Option<u64> = None;
        let unload_span = if page.child.is_none() {
            let old_doc_seq = self.doc(page).map(|d| d.nav.current_doc_seq()).unwrap_or(0);
            let old_entry_key = self.doc(page).map(|d| d.nav.current_entry_key()).unwrap_or(0);
            let is_first_blank = self.doc(page).is_some_and(|d| d.nav.is_first_blank());
            if !is_first_blank && old_doc_seq > 0 {
                let (mut eligible, mut nrr) = self.evaluate_bfcache_and_nrr(page.page, history);
                let try_closable_in_pagehide = !eligible
                    && history != HistoryHandling::Reload
                    && nrr.children.as_deref().is_some_and(|c| c.is_empty())
                    && nrr
                        .reasons
                        .as_deref()
                        .is_some_and(|rs| !rs.is_empty() && rs.iter().all(|r| matches!(r.reason.as_str(), "websocket" | "rtc" | "mediastream")));
                let mut pagehide_ran_for_bfcache = false;
                if eligible || try_closable_in_pagehide {
                    if let Some(old_dom) = self.doc(page).and_then(|d| d.main_frame.page_dom.clone()) {
                        pyro_webapi::lifecycle::enter_bfcache(&old_dom);
                        pagehide_ran_for_bfcache = true;
                    }
                    let child_doms: Vec<Rc<pyro_webapi::PageDom>> = self
                        .page(page.page)
                        .map(|p| {
                            p.frames
                                .children
                                .borrow()
                                .values()
                                .filter_map(|c| c.main_frame.page_dom.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    for child_dom in child_doms {
                        pyro_webapi::lifecycle::enter_bfcache(&child_dom);
                    }
                    if pagehide_ran_for_bfcache {
                        let recheck = self.evaluate_bfcache_and_nrr(page.page, history);
                        eligible = recheck.0;
                        nrr = recheck.1;
                    }
                }
                if eligible {
                    bfcache_park = Some(old_doc_seq);
                    None
                } else {
                    if history != HistoryHandling::Reload && old_entry_key > 0 {
                        if let Some(p) = self.page_mut(page.page) {
                            p.not_restored.insert(old_entry_key, nrr);
                        }
                    }
                    self.unload_documents_inner(page, pagehide_ran_for_bfcache)
                }
            } else {
                self.unload_documents(page)
            }
        } else {
            self.unload_documents(page)
        };
        let bfcache_meta = bfcache_park.and_then(|doc_seq| {
            let d = self.doc(page)?;
            Some((
                doc_seq,
                d.main_frame.url.clone(),
                d.main_frame.base_url.clone(),
                d.main_frame.origin.clone(),
                d.main_frame.opaque_origin,
                d.main_frame.loader_id.clone(),
                d.main_frame.sandbox,
                d.main_frame.dom_content_loaded,
                d.main_frame.loaded,
            ))
        });
        let host = self.page(page.page).ok_or(JsError::ContextDestroyed)?.frames.clone();
        self.cancel_pending_document(page);
        if bfcache_meta.is_some() {
            host.park_focus(page);
        } else {
            host.invalidate_focus(page, false);
        }
        host.clear_pending_child_restores(page);
        let child_snaps = host.snapshot_children(page);
        if let Some(d) = self.doc(page) {
            let same_url_replace = history == HistoryHandling::Push && d.nav.url() == opts.url;
            if history == HistoryHandling::Replace {
                d.nav.clear_leaving_child_histories();
            } else {
                d.nav.save_leaving_child_histories(child_snaps, history == HistoryHandling::Reload || same_url_replace);
            }
        }
        let mut parked_children = if bfcache_meta.is_some() {
            host.take_children()
        } else {
            host.retire_children(page);
            host.drain_retired();
            std::collections::BTreeMap::new()
        };
        if page.child.is_none() {
            let p = self.page_mut(page.page).expect("page");
            p.main_frame.realms = host.root.borrow().realms.clone();
            if let Ok(u) = url::Url::parse(&opts.url) {
                if !u.username().is_empty() || u.password().is_some() {
                    p.top_credentials = Some((u.origin(), u.username().to_owned(), u.password().map(str::to_owned)));
                } else if p.top_credentials.as_ref().is_some_and(|(orig, _, _)| *orig != u.origin()) {
                    p.top_credentials = None;
                }
            }
        }
        let inherited = self
            .doc(page)
            .and_then(|d| d.main_frame.parent.clone())
            .and_then(|id| host.key(&id))
            .and_then(|key| host.frame(key));
        // What an about:blank document inherits: its parent frame's origin
        // and base URL, or for a popup's top-level frame its opener's.
        let inherit_from: Option<(String, u64, String)> = match &inherited {
            Some(parent) => Some((parent.origin.clone(), parent.opaque_origin, parent.base_url.clone())),
            None if page.child.is_none() => self.page(page.page).and_then(|p| p.opener_origin.clone()),
            None => None,
        };
        // Attribute changes do not alter the active document's policy. Apply
        // the owner and ancestor restrictions when the next document commits.
        let is_blank = matches_about_blank(&opts.url);
        let is_srcdoc = matches_about_srcdoc(&opts.url);
        let (mut sandbox, own_sandbox_opaque) = if let Some(owner) = self.doc(page).and_then(|d| d.main_frame.owner) {
            let mut flags = queued_sandbox
                .unwrap_or_else(|| frames::Sandbox::parse(host.dom.borrow().get_attribute(owner, "sandbox").ok().flatten()));
            if is_blank || is_srcdoc {
                let (csp_attr, is_iframe) = {
                    let dom = host.dom.borrow();
                    let is_iframe = dom.element(owner).is_ok_and(|el| el.is_html() && &*el.name.local == "iframe");
                    (dom.get_attribute(owner, "csp").ok().flatten().map(str::to_owned), is_iframe)
                };
                if is_iframe {
                    let parent_key = host.parent_key(page);
                    let parent_req = self.doc(parent_key).and_then(|d| d.required_csp.clone());
                    let parent_url = inherited.as_ref().map_or("about:blank", |f| f.url.as_str());
                    if let Some(req) = crate::csp_embedded::required_policy(csp_attr.as_deref(), parent_req.as_deref(), parent_url) {
                        if let Some(csp_flags) = frames::Sandbox::from_csp(&req) {
                            flags.merge(csp_flags);
                        }
                    }
                }
            }
            let own_opaque = flags.opaque;
            if let Some(parent) = &inherited {
                flags.merge(parent.sandbox);
            }
            (flags, own_opaque)
        } else {
            // A top-level document: the page's script switch, which its
            // frames inherit like a sandbox without `allow-scripts`, and a popup's sandboxing
            // flags from its creator (HTML "popup sandboxing flag set").
            let disabled = self.page(page.page).is_some_and(|p| p.script_execution_disabled);
            let mut flags = self.page(page.page).and_then(|p| p.popup_sandbox).unwrap_or_default();
            flags.scripts_disabled |= disabled;
            let own_opaque = flags.opaque;
            (flags, own_opaque)
        };
        // The response's CSP `sandbox` directive: its other flags join when the document is made
        // (`Browser::begin_document`), its opaque origin now.
        if let Some(flags) = csp_sandbox {
            sandbox.opaque |= flags.opaque;
        }
        self.doc_mut(page).ok_or(JsError::ContextDestroyed)?.main_frame.sandbox = sandbox;
        let popup_about = if is_blank && page.child.is_none() {
            self.page(page.page)
                .and_then(|p| p.popup.as_ref().and_then(|t| t.take_navigator_about_base(&opts.url)))
        } else {
            None
        };
        let traverse_origin = self.traverse_local_origin.remove(&page).filter(|_| history == HistoryHandling::Traverse);
        let inherit_url = (is_blank || is_srcdoc) && inherit_from.is_some();
        let actual_origin = if sandbox.opaque || plugin_opaque {
            "null".to_string()
        } else if let Some((ref nav_origin, _)) = popup_about {
            nav_origin.clone()
        } else if (is_blank || is_srcdoc) && history == HistoryHandling::Traverse {
            traverse_origin
                .or_else(|| inherit_from.as_ref().map(|c| c.0.clone()))
                .unwrap_or_else(|| origin.to_string())
        } else if is_blank && opts.initiator_base_url.is_some() {
            opts.initiator_origin
                .clone()
                .or_else(|| inherit_from.as_ref().map(|c| c.0.clone()))
                .unwrap_or_else(|| origin.to_string())
        } else if inherit_url {
            inherit_from.as_ref().expect("creator").0.clone()
        } else {
            origin.to_string()
        };
        let blob_creator_token = if opts.url.starts_with("blob:") && actual_origin == "null" && !own_sandbox_opaque {
            loader::blob_creator(self, page.page, &opts.url)
                .and_then(|(creator_host, creator_key)| creator_host.frame(creator_key))
                .filter(|f| f.origin == "null")
                .map(|f| f.opaque_origin)
        } else {
            None
        };
        let token = if let Some(t) = blob_creator_token {
            t
        } else if inherit_url && !own_sandbox_opaque && !plugin_opaque && !csp_sandbox.is_some_and(|f| f.opaque) {
            inherit_from.as_ref().expect("creator").1
        } else {
            self.next()
        };
        let base_url = if let Some((_, nav_base)) = popup_about {
            nav_base
        } else if (is_blank || is_srcdoc) && opts.initiator_base_url.is_some() {
            opts.initiator_base_url.clone().unwrap()
        } else if inherit_url {
            inherit_from.as_ref().expect("creator").2.clone()
        } else {
            opts.url.clone()
        };
        let previous_origin = self.doc(page).map(|d| d.main_frame.origin.clone());
        {
            let mut state = self.doc_mut(page).ok_or(JsError::ContextDestroyed)?;
            state.main_frame.origin = actual_origin.clone();
            state.main_frame.opaque_origin = token;
            state.main_frame.base_url = base_url.clone();
        }
        self.sync_root(page.page);
        let allow_sticky_activation = !cross_redirect || is_blank || is_srcdoc;
        let page_dom = self.create_document_bindings(page, &opts.url, &loader_id, allow_sticky_activation)?;
        if plugin_opaque {
            page_dom.set_opaque_origin(true);
        }
        if page.child.is_none() && self.page(page.page).is_some_and(|p| p.script_closable) {
            page_dom.set_script_closable(true);
        }
        // Sub-resources of an external layout engine resolve against the
        // document's base (a srcdoc document inherits its parent's).
        page_dom.set_base_url(&base_url);
        if let Some(previous) = self.doc(page).map(|p| p.main_frame.loader_id.clone()) {
            self.forget_network_activity(page, &previous);
        }
        // pyro: what the previous document's layout loaded, or still waits for, is its alone: gone
        // with it (`SubresourceBodies::forget_document`).
        if let (Some(previous), Some(p)) = (self.doc(page).map(|d| document_client(&d.main_frame)), self.page(page.page)) {
            if !previous.ends_with(&format!("#{}", loader_id.0)) {
                p.frames.layout_bodies.forget_document(&previous);
            }
        }
        let scripts = self.page(page.page).ok_or(JsError::ContextDestroyed)?.init_scripts.clone();
        // The new document's Document-Isolation-Policy (a fetched one's was decided by the loader).
        let new_isolation = match self.isolation_next.take() {
            Some((key, policy)) if key == page => policy,
            _ => self.creator_isolation(page).unwrap_or(0),
        };
        // Known before the document's realm is made: a frame's WindowProxy is keyed by it (`frames::proxy_key`), and
        // a realm made under another policy than the document's would take the proxy of the documents without one.
        page_dom.set_document_isolation(new_isolation);
        // The old state of an outbound view transition goes to a document of the same origin only
        // (never an opaque one: a CSP-sandboxed response, a sandboxed frame's): its images are
        // script-readable there, and never across a Document-Isolation-Policy change (another agent cluster), through the transition pseudo-elements' computed style and
        // `getAnimations`.
        if let Some(outbound) = outbound {
            if lends_old_state(&actual_origin, sandbox.opaque, outbound.origin(), old_isolation, new_isolation) {
                page_dom.set_inbound_transition(outbound);
            }
        }
        let (frame_id, mut old, scripts, nav, old_dom, initial_same_origin, parked_bfcache, target_entry_key) = {
            let mut p = self.doc_mut(page).ok_or(JsError::Type("no such page".into()))?;
            p.main_frame.network_idle = NetworkIdle::default();
            // HTML Window reuse: the initial about:blank document of a frame,
            // replaced by a document of its own origin.
            let blank_loaded = (p.main_frame.loaded || page.child.is_none())
                && p.main_frame.page_dom.as_ref().is_some_and(|d| d.blank_requested());
            let initial_same_origin = !blank_loaded
                && p.main_frame.page_dom.as_ref().map_or(0, |d| d.document_isolation()) == new_isolation
                && p.nav.is_initial_blank()
                && previous_origin.as_deref() == Some(actual_origin.as_str())
                && actual_origin != "null";
            p.main_frame.origin = actual_origin.clone();
            p.main_frame.dom_content_loaded = false;
            p.main_frame.loaded = false;
            let mut old = std::mem::take(&mut p.main_frame.realms);
            // The previous document (and its in-flight loads) is gone.
            p.pending_loader = None;
            p.pending_cancel = None;
            p.load = None;
            let old_stylesheets = std::mem::take(&mut p.stylesheets);
            let old_images = std::mem::take(&mut p.images);
            let old_preloads = std::mem::take(&mut p.preloads);
            let old_speculation = std::mem::take(&mut p.speculation);
            let old_refresh = std::mem::take(&mut p.refresh);
            let old_required_csp = std::mem::replace(&mut p.required_csp, required_csp);
            let old_required_dp = std::mem::replace(&mut p.required_document_policy, required_dp);
            let old_csp_sandbox = std::mem::replace(&mut p.csp_sandbox, csp_sandbox);
            let mut old_dom = p.main_frame.page_dom.replace(page_dom.clone());
            let parked_bfcache = match (bfcache_meta, old_dom.as_ref()) {
                (
                    Some((doc_seq, url, base_url, origin, opaque_origin, loader_id, sandbox, dom_content_loaded, loaded)),
                    Some(_),
                ) => {
                    let dom_rc = old_dom.take().expect("old_dom");
                    let partition_site = dom_rc.cookie_partition_key();
                    dom_rc.bfcache_gate().enter();
                    let realms = std::mem::take(&mut old);
                    for r in &realms {
                        window::suspend_timers(&r.realm);
                    }
                    let (nav_hooks, nav_modules) = p.nav.take_navigation_hooks_for_bfcache();
                    let children = std::mem::take(&mut parked_children);
                    for child in children.values() {
                        if let Some(cd) = &child.main_frame.page_dom {
                            cd.bfcache_gate().enter();
                        }
                        for r in &child.main_frame.realms {
                            window::suspend_timers(&r.realm);
                        }
                    }
                    let dom_ref = dom_rc.dom.clone();
                    let doc_node = dom_rc.document();
                    Some(BfCacheEntry {
                        doc_seq,
                        url,
                        partition_site,
                        parked_at: crate::clock::now(),
                        base_url,
                        origin,
                        opaque_origin,
                        loader_id,
                        sandbox,
                        dom_content_loaded,
                        loaded,
                        realms,
                        page_dom: dom_rc,
                        dom: dom_ref,
                        document: doc_node,
                        stylesheets: old_stylesheets,
                        images: old_images,
                        preloads: old_preloads,
                        speculation: old_speculation,
                        refresh: old_refresh,
                        required_csp: old_required_csp,
                        required_document_policy: old_required_dp,
                        csp_sandbox: old_csp_sandbox,
                        nav_hooks,
                        nav_modules,
                        children,
                    })
                }
                _ => None,
            };
            // What the commit replaces: nothing (a new frame's first
            // document) or the initial about:blank one as it was made; that
            // one given content, written with document.open() (it is not
            // "initial" any more) or filled through DOM APIs; or a loaded
            // document.
            let replaced = match &old_dom {
                None => Replaced::Nothing,
                Some(old) if p.nav.is_first_blank() => {
                    if !p.nav.is_initial_blank() || bindings::blank_document_has_content(old) {
                        Replaced::FilledBlank
                    } else {
                        Replaced::Nothing
                    }
                }
                Some(_) => Replaced::Loaded,
            };
            p.main_frame.dom = Some(page_dom.dom.clone());
            p.main_frame.document = Some(page_dom.document());
            p.main_frame.url = opts.url.clone();
            p.main_frame.loader_id = loader_id.clone();
            p.main_frame.unreachable = unreachable.clone();
            let entry_url = unreachable.as_ref().map_or(opts.url.as_str(), |u| u.url.as_str());
            drop(p);
            if unreachable.is_none() && !is_blank && !opts.url.starts_with("about:") {
                let normalized = url::Url::parse(&opts.url)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| opts.url.clone());
                if let Some(ctx_id) = self.page(page.page).map(|page_state| page_state.context) {
                    if let Some(c) = self.contexts.iter_mut().find(|c| c.id == ctx_id) {
                        c.visited_urls.insert(normalized);
                    }
                }
            }
            let restores = if history == HistoryHandling::Traverse {
                self.doc(page).map(|d| d.nav.target_child_histories()).unwrap_or_default()
            } else {
                Vec::new()
            };
            if !restores.is_empty() {
                if let Some(host) = self.page(page.page).map(|ps| ps.frames.clone()) {
                    host.set_pending_child_restores(page, restores);
                }
            }
            let p = self.doc_mut(page).ok_or(JsError::Type("no such page".into()))?;
            // Navigation Timing: the unload event of the document this one replaces is exposed
            // when both are same-origin (and no real previous document: not the initial blank).
            p.nav.set_unload_span(
                unload_span.filter(|_| !p.nav.is_first_blank() && previous_origin.as_deref() == Some(actual_origin.as_str()) && actual_origin != "null"),
            );
            p.nav.commit_document_at(&opts.url, entry_url, history, None);
            let target_entry_key = p.nav.current_entry_key();
            if entry_url.starts_with("blob:") || entry_url.starts_with("data:") || entry_url.starts_with("about:") {
                p.nav.set_current_local_required_csp(p.required_csp.clone());
            }
            if is_srcdoc || is_blank {
                p.nav.set_current_about_base_url(Some(base_url.clone()));
            }
            p.nav.set_document(Some((page_dom.dom.clone(), page_dom.document())));
            p.nav.set_page_dom(&page_dom);
            if let Some(urls) = p.nav.crossdoc_navigation_urls() {
                page_dom.set_crossdoc_navigation(urls);
            }
            (
                p.main_frame.id.clone(),
                old,
                scripts.clone(),
                p.nav.clone(),
                (old_dom, replaced),
                initial_same_origin,
                parked_bfcache,
                target_entry_key,
            )
        };
        if let Some(entry) = parked_bfcache {
            if let Some(p) = self.page_mut(page.page) {
                p.bfcache.retain(|e| e.doc_seq != entry.doc_seq);
                p.bfcache.push(entry);
                while p.bfcache.len() > 4 {
                    let evicted = p.bfcache.remove(0);
                    dispose_bfcache_entry(evicted);
                }
            }
        }
        if page.child.is_none() {
            if history == HistoryHandling::Traverse {
                let redirected = self.doc(page).is_some_and(|d| d.nav.had_redirect());
                let nrr = self.page_mut(page.page).and_then(|p| p.not_restored.remove(&target_entry_key));
                page_dom.set_not_restored_reasons(if redirected { None } else { nrr });
            } else if history == HistoryHandling::Reload {
                page_dom.set_not_restored_reasons(None);
            }
        }
        if let Some(host) = self.page(page.page).map(|p| p.frames.clone()) {
            host.store_ancestor_origins(page);
        }
        if page.child.is_none() {
            // The document that asked for the speculation-rules prefetches is gone.
            self.sweep_prefetches();
        }
        let (old_dom, replaced) = old_dom;
        // A child frame's or popup's initial about:blank Window made reusable
        // (`FrameHost::reuse_realm`) becomes the new document's: it keeps its
        // realm, event target and what script put on it, as browsers keep
        // the Window object.
        let reused = match &old_dom {
            // (A frame whose `credentialless` changed gets a new Window: another storage partition's.)
            // (Nor does a document of another Document-Isolation-Policy: another agent cluster.)
            Some(dom)
                if initial_same_origin
                    && dom.reusable_window()
                    && dom.is_credentialless() == page_dom.is_credentialless()
                    && dom.document_isolation() == new_isolation =>
            {
                let at = old.iter().position(|r| {
                    r.world.is_none() && !r.realm.is_deferred() && !r.realm.is_disposed() && !r.realm.is_lingering()
                });
                match at {
                    Some(at) if pyro_webapi::adopt_window(dom, &page_dom, old[at].realm.id()) => {
                        let r = old.remove(at);
                        window::cancel_timers(&r.realm);
                        pyro_webapi::lifecycle::realm_disposed(dom, r.realm.id());
                        Some(r.realm)
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        nav.clear_navigation_hooks_except(reused.as_ref().map(|r| r.id()));
        // A child frame's previous document stays usable while script of
        // other documents holds it (its parent's, through a saved
        // `contentDocument`): HTML only makes it not fully active. Its realms
        // linger until nothing reaches them (`Realm::linger`); the engine
        // disposes them after a collection finds them dead.
        let linger = page.child.is_some() && old_dom.is_some();
        if let Some(dom) = &old_dom {
            dom.set_navigated_away();
            if linger {
                dom.detach();
            } else {
                dom.dispose();
            }
        }
        let mut lingered = true;
        for r in old {
            if linger {
                window::release_roots(&r.realm);
            } else {
                window::cancel_timers(&r.realm);
            }
            let id = r.realm.id();
            if let Some(dom) = &old_dom {
                if linger {
                    pyro_webapi::lifecycle::realm_detached(dom, id);
                } else {
                    pyro_webapi::lifecycle::realm_disposed(dom, id);
                }
            }
            if !(linger && r.realm.linger()) {
                lingered = false;
                r.realm.dispose();
            }
            self.emit(page.page, PageEvent::RealmDestroyed { frame_id: frame_id.clone(), realm: id });
        }
        if linger && !lingered {
            if let Some(dom) = &old_dom {
                dom.dispose();
            }
        }
        if let Some(dom) = &old_dom {
            let _ = dom.dom.borrow_mut().set_document_active(dom.document(), false);
        }
        // The previous document is garbage now, as a closed page's is: collect
        // it before the next one boots instead of waiting for JSC's heuristics.
        // Measured on 80 navigations of a 2 MB React bundle: the process
        // plateaus at 218 MB instead of 629 MB, for about 5 ms per navigation.
        // A page's first document and its untouched initial about:blank one
        // leave nothing that pays for a full collection: a test's first `goto`
        // collected the whole heap for a blank page's two realms. Its
        // footprint still counts as a low point for later closes. An initial
        // document given content is collected only once the process has grown
        // past the gate, and then later (`Engine::defer_release_if_due`):
        // `page.setContent` of 40k nodes and a 1M-object array stayed after
        // the `goto` (81 MB, 26 MB released), while a `<style>` an init script
        // added had the idle loop drop the next page's compiled code. (What a
        // script kept on the blank document's window alone, with no node, is
        // left to the next release or JavaScriptCore's own collections.)
        drop(old_dom);
        match replaced {
            Replaced::Loaded if page.child.is_none() => self.engine.release_navigated(),
            Replaced::Loaded | Replaced::FilledBlank => self.engine.defer_release_if_due(),
            Replaced::Nothing => self.engine.note_release_point(),
        }
        // Worlds: main plus every world named by an init script.
        let mut worlds: Vec<Option<String>> = vec![None];
        for s in &scripts {
            if s.world.is_some() && !worlds.contains(&s.world) {
                worlds.push(s.world.clone());
            }
        }
        self.sync_root(page.page);
        for world in worlds {
            match (&world, &reused) {
                (None, Some(realm)) => host.reuse_realm(page, nav.clone(), realm)?,
                _ => {
                    host.make_realm(page, nav.clone(), world)?;
                }
            }
        }
        if page.child.is_none() {
            let p = self.page_mut(page.page).expect("page");
            p.main_frame.realms = host.root.borrow().realms.clone();
            if let Ok(u) = url::Url::parse(&opts.url) {
                if !u.username().is_empty() || u.password().is_some() {
                    p.top_credentials = Some((u.origin(), u.username().to_owned(), u.password().map(str::to_owned)));
                } else if p.top_credentials.as_ref().is_some_and(|(orig, _, _)| *orig != u.origin()) {
                    p.top_credentials = None;
                }
            }
        }
        self.emit(
            page.page,
            PageEvent::FrameNavigated {
                frame_id,
                loader_id,
                url: opts.url.clone(),
                reason: opts.reason,
                cdp_request_id: opts.cdp_request_id,
                timestamp: self.timestamp(),
                unreachable_url: unreachable.map(|u| u.url),
            },
        );
        Ok(())
    }

    /// Creates (or returns) an isolated world realm in the page's main frame
    /// (`Page.createIsolatedWorld`).
    pub fn isolated_world(&mut self, page: PageId, name: &str) -> Result<Realm, JsError> {
        let frame = self.page(page).ok_or(JsError::ContextDestroyed)?.main_frame.id.clone();
        self.isolated_world_in_frame(page, &frame, name)
    }

    /// Closes a page, disposing its realms and cancelling timers. Its
    /// documents unload first (`pagehide`, `visibilitychange`, `unload`), as
    /// a tab Chrome closes.
    pub fn close_page(&mut self, page: PageId) -> bool {
        let Some(at) = self.page_index(page) else { return false };
        // (A tab a prerender was activated in is closed under its old id too.)
        let page = self.pages[at].id;
        self.unload_documents(page.into());
        self.dispose_page(page)
    }

    fn dispose_page(&mut self, page: PageId) -> bool {
        self.dispose_page_for(page, None)
    }

    /// `dispose_page`; with `activation` (the prerendered page that takes the tab, the navigation's
    /// history handling and URL) the tab's state moves to that page before this one is dropped, and
    /// the tab's extended navigation (Bounce Tracking) goes on.
    fn dispose_page_for(&mut self, page: PageId, activation: Option<(PageId, HistoryHandling, &str)>) -> bool {
        let Some(pos) = self.page_index(page) else { return false };
        // (An id the embedder knows an activated prerender by: the page itself.)
        let page = self.pages[pos].id;
        self.cancel_pending_document(page.into());
        // Bounce Tracking Mitigations: a closing tab ends its extended navigation.
        if activation.is_none() {
            self.bounce_page_closed(page);
        }
        let host = self.pages[pos].frames.clone();
        let was_window_focused = host.window_has_focus();
        let popup_creator = self.pages[pos].popup_creator;
        host.invalidate_focus(page.into(), false);
        host.retire_children(page.into());
        host.drain_retired_disposing();
        let loader = self.pages[pos].main_frame.loader_id.clone();
        self.forget_network_activity(page.into(), &loader);
        self.pages[pos].main_frame.realms = host.root.borrow().realms.clone();
        self.pages[pos].root_dirty.set(true);
        let mut p = self.pages.remove(pos);
        if let Some((into, history, url)) = activation {
            self.adopt_tab(into, &mut p, history, url);
        } else if was_window_focused {
            if let Some(opener) = popup_creator {
                if let Some(opener_host) = self.page(opener).map(|op| op.frames.clone()) {
                    opener_host.set_window_focused(true);
                }
            }
        }
        let mut lingered = activation.is_none() && p.main_frame.page_dom.is_some();
        if let Some(dom) = &p.main_frame.page_dom {
            if activation.is_none() {
                dom.set_window_closed(true);
                dom.detach();
            } else {
                dom.dispose();
            }
            // The document leaves its DOM store, as a navigated-away or removed frame's does: a
            // popup shares its opener's store (and the opener its popups'), which outlives this page,
            // so its tree is freed by the store's collection rather than with the store.
            let _ = dom.dom.borrow_mut().set_document_active(dom.document(), false);
        }
        for r in &p.document.main_frame.realms {
            let id = r.realm.id();
            if activation.is_none() {
                window::release_roots(&r.realm);
                if let Some(dom) = &p.main_frame.page_dom {
                    pyro_webapi::lifecycle::realm_detached(dom, id);
                }
                if !r.realm.linger() {
                    lingered = false;
                    r.realm.dispose();
                }
            } else {
                window::cancel_timers(&r.realm);
                if let Some(dom) = &p.main_frame.page_dom {
                    pyro_webapi::lifecycle::realm_disposed(dom, id);
                }
                r.realm.dispose();
            }
            self.emit(page, PageEvent::RealmDestroyed { frame_id: p.main_frame.id.clone(), realm: id });
        }
        if activation.is_none() && !lingered {
            if let Some(dom) = &p.main_frame.page_dom {
                dom.dispose();
            }
        }
        for entry in std::mem::take(&mut p.bfcache) {
            dispose_bfcache_entry(entry);
        }
        self.emit(page, PageEvent::FrameDestroyed { frame_id: p.main_frame.id.clone() });
        drop(p);
        // A page a prerender was activated in is gone: so is the name it was known by.
        if activation.is_none() {
            self.forget_aliases_of(page);
        }
        // The page's speculation-rules prefetches go with it.
        self.sweep_prefetches();
        self.engine.release_closed();
        true
    }

    /// Defers `task` onto the matching parked `PageDom` if `loader` belongs to a document
    /// currently in `page_id`'s BFCache (top-level or child frame). Returns `true` if deferred.
    pub(crate) fn defer_bfcache_task_for_loader(
        &self,
        page_id: PageId,
        loader: &LoaderId,
        task: Box<dyn FnOnce()>,
    ) -> bool {
        let Some(p) = self.page(page_id) else {
            return false;
        };
        for entry in &p.bfcache {
            if entry.loader_id == *loader {
                entry.page_dom.defer_bfcache_task(task);
                return true;
            }
            for child in entry.children.values() {
                if child.main_frame.loader_id == *loader {
                    if let Some(cd) = &child.main_frame.page_dom {
                        cd.defer_bfcache_task(task);
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Evaluates BFCache eligibility and builds the `NotRestoredReasons` tree for `page_id`'s
    /// current top-level document and its descendant iframes.
    fn evaluate_bfcache_and_nrr(
        &self,
        page_id: PageId,
        history: HistoryHandling,
    ) -> (bool, pyro_webapi::performance::NotRestoredReasons) {
        use pyro_webapi::performance::{NotRestoredReasonDetails, NotRestoredReasons};
        let Some(p) = self.page(page_id) else {
            return (
                false,
                NotRestoredReasons { src: None, id: None, name: None, url: None, reasons: Some(Vec::new()), children: Some(Vec::new()) },
            );
        };
        let top_url = p.main_frame.url.clone();
        let top_origin = p.main_frame.origin.clone();
        let top_dom = p.main_frame.page_dom.clone();
        let mut reasons: Vec<String> = top_dom.as_ref().map(|d| d.bfcache_blocking_reasons()).unwrap_or_default();
        if p.popup.is_some() || p.frames.opener.borrow().is_some() {
            if !reasons.iter().any(|r| r == "related-active-contents") {
                reasons.push("related-active-contents".to_owned());
            }
        }
        let host = p.frames.clone();
        let root_key = FrameKey::from(page_id);
        let root_id = p.main_frame.id.clone();

        fn build_child(
            host: &frames::FrameHost,
            top_origin: &str,
            parent_dom: Option<&Rc<pyro_webapi::PageDom>>,
            parent_base: &str,
            child_key: FrameKey,
            cross_origin_blocked: &mut bool,
        ) -> (NotRestoredReasons, bool) {
            let Some(frame) = host.frame(child_key) else {
                return (
                    NotRestoredReasons { src: None, id: None, name: None, url: None, reasons: None, children: None },
                    false,
                );
            };
            let (id, name, src) = match (parent_dom, frame.owner) {
                (Some(pdom), Some(owner)) => {
                    let dom = pdom.dom.borrow();
                    let id = dom.get_attribute(owner, "id").ok().flatten().map(str::to_owned);
                    let name = dom.get_attribute(owner, "name").ok().flatten().map(str::to_owned);
                    let src = dom.get_attribute(owner, "src").ok().flatten().map(|s| {
                        url::Url::parse(parent_base)
                            .ok()
                            .and_then(|b| b.join(s).ok())
                            .map(|u| u.to_string())
                            .unwrap_or_else(|| s.to_owned())
                    });
                    (id, name, src)
                }
                _ => (None, None, None),
            };
            let own_reasons: Vec<String> = frame
                .page_dom
                .as_ref()
                .map(|d| d.bfcache_blocking_reasons())
                .unwrap_or_default();
            let same_origin = top_origin != "null" && frame.origin == top_origin;
            let mut child_list = Vec::new();
            let mut any_desc_blocked = !own_reasons.is_empty();
            let direct_children: Vec<FrameKey> = host
                .keys()
                .into_iter()
                .filter(|&k| k != child_key && host.frame(k).is_some_and(|f| f.parent.as_ref() == Some(&frame.id)))
                .collect();
            for gc in direct_children {
                let (gc_nrr, gc_blocked) = build_child(
                    host,
                    top_origin,
                    frame.page_dom.as_ref(),
                    &frame.base_url,
                    gc,
                    cross_origin_blocked,
                );
                any_desc_blocked |= gc_blocked;
                child_list.push(gc_nrr);
            }
            if same_origin {
                let nrr = NotRestoredReasons {
                    src,
                    id,
                    name,
                    url: Some(frame.url.clone()),
                    reasons: Some(own_reasons.into_iter().map(|reason| NotRestoredReasonDetails { reason }).collect()),
                    children: Some(child_list),
                };
                (nrr, any_desc_blocked)
            } else {
                if any_desc_blocked {
                    *cross_origin_blocked = true;
                }
                let nrr = NotRestoredReasons {
                    src,
                    id,
                    name,
                    url: None,
                    reasons: None,
                    children: None,
                };
                (nrr, any_desc_blocked)
            }
        }

        let direct_children: Vec<FrameKey> = host
            .keys()
            .into_iter()
            .filter(|&k| k != root_key && host.frame(k).is_some_and(|f| f.parent.as_ref() == Some(&root_id)))
            .collect();
        let mut children = Vec::with_capacity(direct_children.len());
        let mut cross_origin_blocked = false;
        let mut any_child_blocked = false;
        for child_key in direct_children {
            let (child_nrr, blocked) = build_child(
                &host,
                &top_origin,
                top_dom.as_ref(),
                &p.main_frame.base_url,
                child_key,
                &mut cross_origin_blocked,
            );
            any_child_blocked |= blocked;
            children.push(child_nrr);
        }
        if cross_origin_blocked && !reasons.iter().any(|r| r == "masked") {
            reasons.push("masked".to_owned());
        }
        let is_http = top_url.starts_with("http://") || top_url.starts_with("https://");
        let loaded = top_dom.as_ref().is_some_and(|d| d.is_completely_loaded());
        let eligible = history != HistoryHandling::Reload
            && is_http
            && loaded
            && reasons.is_empty()
            && !any_child_blocked;
        let nrr = NotRestoredReasons {
            src: None,
            id: None,
            name: None,
            url: Some(top_url),
            reasons: Some(reasons.into_iter().map(|reason| NotRestoredReasonDetails { reason }).collect()),
            children: Some(children),
        };
        (eligible, nrr)
    }

    /// Starts loading a restored child session history entry when its container traverses back.
    pub(crate) fn restore_child_history_entry(&mut self, key: FrameKey, lid: &LoaderId, entry: &nav::Entry) {
        let Some(host) = self.page(key.page).map(|p| p.frames.clone()) else { return };
        let Some(frame) = host.frame(key) else { return };
        if &frame.loader_id != lid {
            return;
        }
        let Some(owner) = frame.owner else { return };
        if !host.dom.borrow().is_connected(owner).unwrap_or(false) {
            return;
        }
        nav::restore_child_entry(self, key, entry);
    }

    /// Restores a top-level document from the back/forward cache if `entry.doc` is parked.
    pub(crate) fn has_live_loader(&self, frame: FrameKey, loader: &LoaderId) -> bool {
        self.doc(frame).is_some_and(|p| p.main_frame.loader_id == *loader)
    }

    pub(crate) fn try_restore_bfcache(&mut self, page_id: PageId, index: usize, entry: &nav::Entry) -> bool {
        let cached = {
            let Some(p) = self.page_mut(page_id) else { return false };
            let Some(pos) = p.bfcache.iter().position(|e| e.doc_seq == entry.doc) else { return false };
            p.bfcache.remove(pos)
        };
        let evicted_reason = if cached.page_dom.bfcache_gate().is_evicted() {
            Some(cached.page_dom.bfcache_gate().eviction_reason().unwrap_or_else(|| "evicted".to_owned()))
        } else if let Some(reason) = cached
            .children
            .values()
            .filter_map(|c| c.main_frame.page_dom.as_ref())
            .find(|d| d.bfcache_gate().is_evicted())
            .map(|d| d.bfcache_gate().eviction_reason().unwrap_or_else(|| "evicted".to_owned()))
        {
            Some(reason)
        } else {
            let ctx = self.page(page_id).map(|p| p.context);
            let cleared = ctx.and_then(|c| self.context_net(c)).is_some_and(|net| {
                net.bfcache_cleared_since(&cached.origin, cached.partition_site.as_deref(), cached.parked_at)
                    || cached.children.values().any(|c| {
                        net.bfcache_cleared_since(&c.main_frame.origin, cached.partition_site.as_deref(), cached.parked_at)
                    })
            });
            cleared.then(|| "cache-cleared".to_owned())
        };
        if let Some(reason) = evicted_reason {
            if let Some(p) = self.page_mut(page_id) {
                p.not_restored.insert(
                    entry.key(),
                    pyro_webapi::performance::NotRestoredReasons {
                        src: None,
                        id: None,
                        name: None,
                        url: Some(cached.url.clone()),
                        reasons: Some(vec![pyro_webapi::performance::NotRestoredReasonDetails { reason }]),
                        children: Some(Vec::new()),
                    },
                );
            }
            dispose_bfcache_entry(cached);
            return false;
        }
        let page = FrameKey::from(page_id);
        let nav = match self.doc(page) {
            Some(d) => d.nav.clone(),
            None => {
                dispose_bfcache_entry(cached);
                return false;
            }
        };
        let leaving_entry = nav.take_traversal_from_entry();
        self.unload_documents(page);
        let host = match self.page(page_id) {
            Some(p) => p.frames.clone(),
            None => {
                dispose_bfcache_entry(cached);
                return false;
            }
        };
        self.cancel_pending_document(page);
        host.invalidate_focus(page, false);
        host.clear_pending_child_restores(page);
        let child_snaps = host.snapshot_children(page);
        nav.save_leaving_child_histories(child_snaps, false);
        host.retire_children(page);
        host.drain_retired();
        let (frame_id, old_realms, old_dom) = {
            let Some(mut p) = self.doc_mut(page) else {
                dispose_bfcache_entry(cached);
                return false;
            };
            p.main_frame.realms = host.root.borrow().realms.clone();
            let old_realms = std::mem::replace(&mut p.main_frame.realms, cached.realms);
            let old_dom = p.main_frame.page_dom.replace(cached.page_dom.clone());
            p.main_frame.dom = Some(cached.dom.clone());
            p.main_frame.document = Some(cached.document);
            p.main_frame.url = entry.url().to_owned();
            let _ = cached.dom.borrow_mut().set_document_url(cached.document, entry.url());
            p.main_frame.base_url = cached.base_url;
            p.main_frame.origin = cached.origin;
            p.main_frame.opaque_origin = cached.opaque_origin;
            p.main_frame.loader_id = cached.loader_id;
            p.main_frame.sandbox = cached.sandbox;
            p.main_frame.dom_content_loaded = cached.dom_content_loaded;
            p.main_frame.loaded = cached.loaded;
            p.main_frame.unreachable = None;
            p.pending_loader = None;
            p.pending_cancel = None;
            p.load = None;
            p.stylesheets = cached.stylesheets;
            p.images = cached.images;
            p.preloads = cached.preloads;
            p.speculation = cached.speculation;
            p.refresh = cached.refresh;
            p.required_csp = cached.required_csp;
            p.required_document_policy = cached.required_document_policy;
            p.csp_sandbox = cached.csp_sandbox;
            (p.main_frame.id.clone(), old_realms, old_dom)
        };
        if let Some(dom) = &old_dom {
            dom.dispose();
            let _ = dom.dom.borrow_mut().set_document_active(dom.document(), false);
        }
        for r in old_realms {
            window::cancel_timers(&r.realm);
            let id = r.realm.id();
            if let Some(dom) = &old_dom {
                pyro_webapi::lifecycle::realm_disposed(dom, id);
            }
            r.realm.dispose();
            self.emit(page_id, PageEvent::RealmDestroyed { frame_id: frame_id.clone(), realm: id });
        }
        let mut child_doms = Vec::with_capacity(cached.children.len());
        let mut child_realms = Vec::new();
        let mut child_navs = Vec::with_capacity(cached.children.len());
        for child in cached.children.values() {
            child_navs.push(child.nav.clone());
            if let Some(cd) = &child.main_frame.page_dom {
                cd.bfcache_gate().exit();
                child_doms.push(cd.clone());
            }
            for r in &child.main_frame.realms {
                window::resume_timers(&r.realm);
                child_realms.push(r.realm.clone());
            }
        }
        host.restore_children(cached.children);
        cached.page_dom.bfcache_gate().exit();
        nav.restore_from_bfcache(index, entry, leaving_entry.as_ref(), cached.nav_hooks, cached.nav_modules);
        nav.set_navigation_destination_url(None);
        nav.set_document(Some((cached.dom, cached.document)));
        nav.set_page_dom(&cached.page_dom);
        self.sync_root(page_id);
        let restored_realms: Vec<pyro_js::Realm> = self
            .doc(page)
            .map(|d| d.main_frame.realms.iter().map(|r| r.realm.clone()).collect())
            .unwrap_or_default();
        for realm in &restored_realms {
            window::resume_timers(realm);
        }
        pyro_webapi::lifecycle::restore_from_bfcache(&cached.page_dom);
        for cd in &child_doms {
            pyro_webapi::lifecycle::restore_from_bfcache(cd);
        }
        nav.notify_navigation_hooks("dispose");
        for child_nav in &child_navs {
            child_nav.notify_navigation_hooks("dispose");
        }
        for realm in &restored_realms {
            window::resume_frames(realm);
        }
        for realm in &child_realms {
            window::resume_frames(realm);
        }
        true
    }

    /// Disposes every page (connection teardown): no script runs.
    pub fn close_all(&mut self) {
        let ids: Vec<PageId> = self.pages.iter().map(|p| p.id).collect();
        for id in ids {
            self.dispose_page(id);
        }
        frames::drop_spare_realm();
        self.engine.drain_finalized();
    }

    /// Builds a main-world realm now for this thread's next page, so page
    /// creation skips interface installation. Call while idle (before the
    /// connection that will use this thread exists).
    pub fn prepare_spare_realm(&self) -> Result<(), JsError> {
        frames::prepare_spare_realm(self.engine.register::<Window>())
    }
}

#[cfg(test)]
mod tests;

impl Drop for Browser {
    fn drop(&mut self) {
        frames::drop_spare_realm();
        self.close_all();
        forget_reported(&self.observer);
        // SAFETY: taken once, here; nothing reads the field afterwards (the
        // remaining fields drop without it).
        let engine = unsafe { std::mem::ManuallyDrop::take(&mut self.engine) };
        if let Some(slot) = self.engine_return.take() {
            *slot.borrow_mut() = Some(engine);
        }
    }
}

/// HTML "matches about:blank": an `about:` URL whose path is `blank`, with no credentials or
/// host, whatever its query and fragment.
pub(crate) fn matches_about_blank(url: &str) -> bool {
    let bytes = url.as_bytes();
    let Some(&first) = bytes.first() else { return false };
    // `url::Url::parse` trims leading C0 controls/spaces (<= 0x20) and strips \t/\r/\n;
    // any URL starting with a printable byte other than 'a'/'A' cannot have scheme "about".
    if first > 0x20 && first != b'a' && first != b'A' {
        return false;
    }
    if url == "about:blank" {
        return true;
    }
    if let Some(rest) = url.strip_prefix("about:blank") {
        if rest.as_bytes().first().is_some_and(|&b| b == b'?' || b == b'#') {
            return true;
        }
    }
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "about"
            && u.path() == "blank"
            && u.username().is_empty()
            && u.password().is_none()
            && u.host().is_none()
    })
}

pub(crate) fn matches_about_srcdoc(url: &str) -> bool {
    let bytes = url.as_bytes();
    let Some(&first) = bytes.first() else { return false };
    if first > 0x20 && first != b'a' && first != b'A' {
        return false;
    }
    if url == "about:srcdoc" {
        return true;
    }
    if let Some(rest) = url.strip_prefix("about:srcdoc") {
        if rest.as_bytes().first().is_some_and(|&b| b == b'?' || b == b'#') {
            return true;
        }
    }
    url::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "about"
            && u.path() == "srcdoc"
            && u.username().is_empty()
            && u.password().is_none()
            && u.host().is_none()
    })
}

/// Whether a navigation to `url` of origin `origin` is same-origin with the document `old_origin`
/// it replaces, for `pageswap`'s activation and the outbound view transition: an about:blank or
/// srcdoc document takes its creator's origin; otherwise the origins match, are not opaque, and no
/// hop of the redirect chain left the origin (`cross_redirect`; also set when the loader gave no
/// hops to prove it).
fn navigation_same_origin(url: &str, old_origin: &str, origin: &str, cross_redirect: bool) -> bool {
    matches_about_blank(url) || matches_about_srcdoc(url) || (old_origin != "null" && old_origin == origin && !cross_redirect)
}

/// Whether the old state of an outbound view transition (of a document of `outbound_origin` and
/// Document-Isolation-Policy `old_isolation`) may go to the document that committed with origin
/// `actual_origin` (`opaque`: sandboxed) and policy `new_isolation`: the same non-opaque origin in the
/// same agent cluster, never across a Document-Isolation-Policy change.
fn lends_old_state(actual_origin: &str, opaque: bool, outbound_origin: &str, old_isolation: Option<u8>, new_isolation: u8) -> bool {
    actual_origin != "null" && !opaque && actual_origin == outbound_origin && old_isolation == Some(new_isolation)
}

#[cfg(test)]
mod view_transition_handoff_tests {
    use super::{lends_old_state, navigation_same_origin};
    use crate::loader::{view_transition_chain_allowed, CoopResponse};

    fn hop(origin: &str) -> CoopResponse {
        CoopResponse { origin: origin.into(), ..Default::default() }
    }

    #[test]
    fn same_origin_same_policy_lends_the_state() {
        assert!(lends_old_state("http://a.test", false, "http://a.test", Some(0), 0));
    }

    #[test]
    fn a_document_isolation_policy_change_lends_nothing() {
        assert!(!lends_old_state("http://a.test", false, "http://a.test", Some(0), 1));
        assert!(!lends_old_state("http://a.test", false, "http://a.test", None, 0));
    }

    #[test]
    fn an_opaque_or_other_origin_lends_nothing() {
        assert!(!lends_old_state("null", false, "null", Some(0), 0));
        assert!(!lends_old_state("http://a.test", true, "http://a.test", Some(0), 0));
        assert!(!lends_old_state("http://b.test", false, "http://a.test", Some(0), 0));
    }

    #[test]
    fn a_group_switch_blocks_the_chain_whatever_the_hops() {
        assert!(!view_transition_chain_allowed(&[hop("http://a.test")], "http://a.test", true));
    }

    #[test]
    fn an_empty_hop_list_gives_a_null_activation() {
        // The loader sets `cross_redirect` when the chain is not proven; the activation exists
        // only for a same-origin navigation.
        let cross_redirect = !view_transition_chain_allowed(&[], "http://a.test", false);
        assert!(cross_redirect);
        assert!(!navigation_same_origin("http://a.test/next", "http://a.test", "http://a.test", cross_redirect));
        let proven = !view_transition_chain_allowed(&[hop("http://a.test")], "http://a.test", false);
        assert!(navigation_same_origin("http://a.test/next", "http://a.test", "http://a.test", proven));
    }
}
