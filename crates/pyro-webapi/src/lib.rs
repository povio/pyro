//! pyro-webapi: JavaScript bindings for the DOM and web platform APIs of
//! pyro, over pyro-js (JavaScriptCore), pyro-dom and pyro-net.
//!
//! Embedding (pyro-browser):
//! 1. `register(&engine)` once, before creating realms.
//! 2. Per page: `PageDom::new(dom, document)`; `page.set_hooks(..)`;
//!    `dom.set_resource_tracking(true)`.
//! 3. Per realm (main world and isolated worlds), right after creation and
//!    before init scripts: `install(&scope, page.clone())`.
//! 4. pyro-browser's `Window` class: `type Parent = EventTarget`,
//!    `def.upcast(|w| w.event_target())` and `define_members::<Window>(def)`.
//! 5. After every task: `page.after_task()`; drain
//!    `dom.take_resource_events()` and pass style events to
//!    `page.apply_style_event`.
//! 6. Before disposing a document's realms on navigation/page teardown:
//!    `page.dispose()`. Per-world removal can use `lifecycle::realm_disposed`.

mod task_signal;
pub mod abort;
mod animation_events;
mod animation_frame;
pub mod animations;
pub mod bounce_tracking;
mod cache_storage;
pub mod coep_report;
mod cookie_store;
mod opfs;
pub mod canvas;
mod canvas_path;
mod clipboard;
mod close_watcher;
mod combobox;
pub mod collections;
mod compression;
mod computed_properties;
pub mod crypto;
mod crypto_subtle;

/// The key maker for Device Bound Session Credentials (`pyro_net::NetClient::set_dbsc_keys`).
pub fn dbsc_keys() -> std::sync::Arc<dyn pyro_net::KeyFactory> {
    std::sync::Arc::new(crypto_subtle::dbsc::SessionKeys)
}
pub mod css;
pub mod css_modules;
mod wasm_esm;
pub mod csp;
pub mod custom;
pub mod data_transfer;
pub mod dbsc_observer;
pub mod dom_rect;
pub mod dom_parser;
mod edit_commands;
mod edit_context;
pub mod editing;
mod editing_globals;
mod encoded_chunks;
mod audio_data;
mod audio_decoder;
mod audio_encoder;
mod image_decoder;
mod video_decoder;
mod video_encoder;
pub mod encoding;
pub mod event;
pub mod extensions;
mod event_source;
pub mod fetch;
pub mod fetch_later;
pub mod file;
pub mod file_reader;
pub mod font_loading;
mod geometry_utils;
mod pseudo_element;
pub mod typed_om;
mod css_parser_api;
pub mod trusted_types;
pub mod csp_report;
pub mod reporting;
pub mod reporting_store;
pub mod form_data;
pub mod formdata;
pub mod fullscreen;
pub(crate) mod pointer_lock;
pub mod permissions_policy;
pub mod document_policy;
mod battery;
mod bluetooth;
mod bluetooth_emulation;
mod gamepad;
mod wake_lock;
mod webmcp;
mod web_locks;
mod media_devices;
mod media_stream;
mod media_recorder;
mod rtc;
mod sframe;
mod webxr;
mod media_session;
mod audio_session;
mod web_share;
mod remote_playback;
mod font_access;
mod presentation;
mod wallet;
mod media_capabilities;
mod network_information;
mod eme;
mod payment;
mod pip;
pub mod pressure;
mod profiler;
mod credentials;
mod fedcm;
mod fedcm_flow;
pub mod credentialless;
mod webauthn;
mod sensors;
mod idle_detection;
mod animation_worklet;
mod paint_worklet;
mod layout_worklet;
mod audio_worklet;
/// Hooks only tests use (feature `test-hooks`, enabled by test builds through dev-dependencies).
#[cfg(feature = "test-hooks")]
pub mod test_hooks {
    pub use crate::paint_worklet::force_graph_fallback_for_tests;
}
pub mod secure_context;
pub mod handlers;
pub mod headers;
pub mod highlights;
pub mod view_transition;
pub mod html;
pub mod html_in_canvas;
pub mod identity;
mod image_decode;
pub mod indexeddb;
pub mod input;
mod integrity;
mod internals;
pub mod intersection_observer;
pub mod layout_api;
pub(crate) mod lazy_module;
pub mod lifecycle;
pub mod media;
mod text_tracks;
pub(crate) mod media_format;
pub mod media_source;
pub mod message_channel;
pub mod module_script;
pub mod mutation_observer;
mod names;
pub mod navigator_extras;
pub mod node;
mod positional_html;
mod scheduler;
mod sanitizer;
mod sanitizer_options;
mod streaming_html;
pub mod observable;
pub mod page;
pub mod perf;
pub mod performance;
pub mod server_timing;
mod pointer_capture;
mod scrollbar_drag;
pub mod popover;
mod interest;
mod permission_element;
mod popup;
mod port_link;
pub mod range;
pub mod render_blocking;
pub mod render_snapshot;
pub mod report_error;
pub mod request;
pub mod resize_observer;
pub mod resource_timing;
pub mod response;
mod service_worker;
mod show_picker;
mod service_worker_scope;
mod smil;
mod svg_animation_element;
pub mod smooth_scroll;
pub mod integrity_policy;
pub mod signature_sri;
pub mod sri;
pub mod storage;
mod storage_access;
mod storage_manager;
mod storage_buckets;
mod streams;
mod structured_clone;
pub mod target;
pub mod thread_state;
pub mod traversal;
mod origin;
mod origin_globals;
mod origin_urls;
pub mod url;
mod url_pattern;
pub use url_pattern::{href_matches, PatternInput};
pub mod url_search_params;
mod usb;
mod user_activation;
pub mod util;
pub mod validity;
pub(crate) mod webaudio;
pub(crate) mod webnn;
pub mod websocket;
pub mod webtransport;
pub mod direct_sockets;
pub mod window;
pub(crate) mod preferences;
pub mod window_features;
pub mod window_message;
pub mod worker;
pub(crate) mod shared_worker;
pub mod svg_use;
mod svg_text;
mod worker_scope;
pub mod xhr;
pub mod xpath;
mod xslt;

use std::rc::Rc;

use pyro_js::{JsResult, Object, Scope, Value};

pub use event::{EventCore, EventData, EventInterface};

/// Delivers `event` at `receiver` (an EventTarget or the global) as a trusted event
/// (`isTrusted`), bypassing `dispatchEvent`'s untrusting: the Navigation API's own events.
pub fn dispatch_trusted_event(s: &Scope<'_>, receiver: Value<'_>, event: Value<'_>) -> JsResult<()> {
    cookie_store::events::dispatch_trusted(s, receiver, event)
}
/// Sets the canceled flag of `event` (an Event object), whether or not it is cancelable: the
/// Navigation API cancels a `navigate` event whose frame its listener removed.
pub fn cancel_event(s: &Scope<'_>, event: Value<'_>) {
    if let Some(data) = s.unwrap::<event::Event>(event) {
        data.state.borrow_mut().canceled = true;
    }
}
pub use media_devices::{rotate_origin_device_salt, set_fake_devices as set_fake_media_devices};
pub use fetch::{FetchLimits, RequestContext};
pub use file_reader::FileReaderLimits;
pub use scheduler::with_idle_scheduling_state;
pub use identity::UserAgentOverride;
pub use navigator_extras::{ContextServices, GeolocationFix, PermissionSetting, UserAgentMetadata};
pub use sensors::SensorReading;
pub use node::{wrap_node, NodeData};
pub use webauthn::WebAuthnError;
pub use page::{AgentClusterGroup, AvailableImage, FrameContainer,
    BodyPart, DialogAnswer, DocumentTiming, DownloadRequest, FocusTarget, FocusTransition, FrameViewportSource,
    ResponsiveFramesSource,
    IframeAttribute, MediaFetchHandle, MediaRequest, MediaResponse, NavigationRequest, PageDom, PageHooks, Partial,
    ScriptWindowRelation,
    PreloadClaimRequest, PreloadClaimResponse, RemotePoster,
};
pub use popup::{
    coop_reporting_active, coop_reporting_documents, document_pip_pages, named_popup_page, navigate_named_popup, note_window_access, note_window_call,
    popup_window_proxy, PopupCommand,
    PopupState, PopupTicket, ACCESS_NOTE,
};
pub use render_blocking::RenderBlocker;
pub use service_worker::{client_id as service_worker_client_id, drop_reserved, fail_client_navigate, navigation_redirect_stop, navigation_route, next_focus_seq, prefetch_redirect_stop, subresource_route, LoadRoute};
pub use storage::{StorageNamespace, StorageSeed};
pub use structured_clone::{
    decode_message as deserialize_message, encode_for_storage as serialize_for_storage, encode_message as serialize_message,
    WireMessage,
};
pub use target::{EventTarget, EventTargetData};
pub use window::{define_members, WindowHost};
pub use worker::{
    hold_for_fork, join_stopped, live_nested_workers, release_after_fork, take_worker_ended, worker_ended,
    InspectTask, WorkerEvent, WorkerHandle, MAX_NESTED_WORKERS, MAX_WORKERS_PER_DOCUMENT,
};
pub use worker_scope::{BufferedEvent, WorkerContext, WorkerEvents};
pub use xhr::XhrLimits;

/// Registers every host class with the engine (call before creating realms).
pub fn register(engine: &pyro_js::Engine) {
    engine.set_wrapper_property_hook(target::pin_wrapper_with_properties);
    engine.register::<target::EventTarget>();
    edit_context::register(engine);
    engine.register::<dom_rect::DomRectReadOnly>();
    engine.register::<dom_rect::DomRect>();
    trusted_types::register(engine);
    engine.register::<scheduler::WebScheduler>();
    storage_access::register(engine);
    event::register(engine);
    perf::register(engine);
    popup::register(engine);
    node::register(engine);
    html::register(engine);
    svg_animation_element::register(engine);
    collections::register(engine);
    css::register(engine);
    layout_api::register(engine);
    canvas::register(engine);
    traversal::register(engine);
    range::register(engine);
    abort::register(engine);
    close_watcher::register(engine);
    message_channel::register(engine);
    media_source::register(engine);
    worker::register(engine);
    shared_worker::register(engine);
    custom::register(engine);
    internals::register(engine);
    file::register(engine);
    engine.register::<file_reader::FileReader>();
    data_transfer::register(engine);
    encoding::register(engine);
    audio_data::register(engine);
    encoded_chunks::register(engine);
    validity::register(engine);
    fetch_later::register(engine);
    window::register(engine);
    preferences::register(engine);
    engine.register::<permissions_policy::PermissionsPolicyApi>();
    engine.register::<origin::Origin>();
    mutation_observer::register(engine);
    intersection_observer::register(engine);
    crypto::register(engine);
    highlights::register(engine);
    form_data::register(engine);
    dom_parser::register(engine);
    resize_observer::register(engine);
    dbsc_observer::register(engine);
    html_in_canvas::register(engine);
    xpath::register(engine);
    engine.register::<storage::Storage>();
    storage_buckets::register(engine);
    engine.register::<indexeddb::IdbFactory>();
    opfs::register(engine);
    engine.register::<cache_storage::CacheHandle>();
    engine.register::<cache_storage::PutOp>();
    engine.register::<headers::Headers>();
    engine.register::<url::URL>();
    engine.register::<url_pattern::URLPattern>();
    engine.register::<url_search_params::URLSearchParams>();
    engine.register::<url_search_params::ParamsIterator>();
    engine.register::<response::Response>();
    engine.register::<request::Request>();
    engine.register::<response::BodySource>();
    engine.register::<xhr::XMLHttpRequestEventTarget>();
    engine.register::<xhr::XMLHttpRequest>();
    engine.register::<xhr::XMLHttpRequestUpload>();
}

/// The JavaScript the bindings of a realm capture before page script runs
/// (install.js, with structured_clone.js as its argument): one script, one
/// evaluation per realm.
const INSTALL_JS: &str = concat!("(", include_str!("install.js"), ")(", include_str!("structured_clone.js"), ")");

/// Evaluates install.js in the realm: its pieces by name.
pub(crate) fn install_helpers<'s>(scope: &Scope<'s>) -> JsResult<Object<'s>> {
    let helpers = scope.eval(INSTALL_JS, Some("pyro://internal/install.js"), 1)?;
    helpers.as_object().ok_or_else(|| pyro_js::JsError::Type("install.js helpers".into()))
}

thread_local! {
    /// The pages of each `Dom` (by address) that keep node wrappers: the
    /// documents of an iframe share their parent's `Dom`, each page with its
    /// own wrapper table.
    static DOM_PAGES: std::cell::RefCell<rustc_hash::FxHashMap<usize, Rc<std::cell::RefCell<Vec<std::rc::Weak<PageDom>>>>>> =
        Default::default();
}

/// [`thread_state::reset_thread`]'s part for `DOM_PAGES`.
fn dom_pages_leftover() -> Option<&'static str> {
    DOM_PAGES.with(|map| {
        let mut map = map.borrow_mut();
        map.retain(|_, pages| pages.borrow().iter().any(|p| p.strong_count() > 0));
        (!map.is_empty()).then_some("lib::DOM_PAGES")
    })
}

/// A node holding listeners keeps its wrapper (and so the listeners) from the
/// moment an insertion connects it (`Dom::set_listener_connected_hook`), in
/// every page sharing the `Dom`.
fn install_listener_connected_hook(page: &Rc<PageDom>) {
    let key = Rc::as_ptr(&page.dom) as usize;
    let (pages, new) = DOM_PAGES.with(|map| {
        let mut map = map.borrow_mut();
        map.retain(|_, pages| pages.borrow().iter().any(|p| p.strong_count() > 0));
        match map.get(&key) {
            Some(pages) => (pages.clone(), false),
            None => {
                let pages = Rc::new(std::cell::RefCell::new(Vec::new()));
                map.insert(key, pages.clone());
                (pages, true)
            }
        }
    });
    {
        let mut list = pages.borrow_mut();
        list.retain(|p| p.strong_count() > 0);
        if !list.iter().any(|p| std::ptr::eq(p.as_ptr(), Rc::as_ptr(page))) {
            list.push(Rc::downgrade(page));
        }
    }
    let mut dom = page.dom.borrow_mut();
    if new || !dom.has_listener_connected_hook() {
        dom.set_listener_connected_hook(Some(Rc::new(move |id, all, callbacks| {
            let Ok(list) = pages.try_borrow() else { return };
            for page in list.iter().filter_map(std::rc::Weak::upgrade) {
                page.keep_connected_listener_node(id, all, callbacks);
            }
        })));
    }
}

/// Installs the page's bindings into a freshly created realm.
pub fn install(scope: &Scope<'_>, page: Rc<PageDom>) -> JsResult<()> {
    install_with_helpers(scope, page).map(drop)
}

/// [`install`], returning the realm's install.js helpers for the embedder's
/// own setup (`accessor`: an enumerable, configurable getter on the global).
pub fn install_with_helpers<'s>(scope: &Scope<'s>, page: Rc<PageDom>) -> JsResult<Object<'s>> {
    install_page(scope, page)
}

/// Binds a realm made for another document to `page` (HTML Window reuse:
/// an iframe's initial about:blank Window, made with
/// [`PageDom::set_reusable_window`], shows the frame's first same-origin
/// document): what [`install_with_helpers`] ties to its page, again for
/// `page`. The global's own attributes (`document`, `window`, the touch
/// handlers), the helpers and the interfaces' hooks stay as they were made
/// ([`adopt_window`] moved the helpers). Call after [`adopt_window`] and
/// with the realm's Window data already `page`'s.
pub fn rebind_window(scope: &Scope<'_>, page: Rc<PageDom>) -> JsResult<()> {
    if page.is_disposed() {
        return Err(pyro_js::JsError::ContextDestroyed);
    }
    let realm = scope.realm();
    page.register_realm(&realm);
    if let Some(define) =
        scope.global().get_atom("Object")?.as_object().map(|o| o.get_atom("defineProperty")).transpose()?
    {
        page.define_properties.borrow_mut().insert(scope.realm_id(), pyro_js::Persistent::new(scope, define));
    }
    let names = scope.impure_names();
    page.dom.borrow_mut().set_named_item_hook(Some(Rc::new(move |name: &str| names.announce(name))));
    install_listener_connected_hook(&page);
    realm.set_embedder(page.clone());
    cookie_store::bind_environment(scope, &page)?;
    cookie_store::events::install_window(scope, &page);
    realm.set_named_properties(Rc::new(window::WindowNamedProperties(page.clone())));
    mutation_observer::bind(scope, &page)
}

/// Moves the Window of `realm` (the main world of `old`, an initial
/// about:blank document) to `new`, the document that reuses it: its event
/// target (so listeners and handlers set on it stay) and its listener
/// holder. `new`'s own Window target, unused so far, is dropped. False (and
/// nothing changed) when the two do not share a DOM or either has no
/// Window target.
pub fn adopt_window(old: &PageDom, new: &Rc<PageDom>, realm: pyro_js::RealmId) -> bool {
    if !Rc::ptr_eq(&old.dom, &new.dom) {
        return false;
    }
    let (old_doc, new_doc) = (old.document(), new.document());
    let Some(old_key) = old.window_keys.borrow().iter().find(|(d, _)| *d == old_doc).map(|(_, k)| *k) else {
        return false;
    };
    let Some(new_key) = new.window_keys.borrow().iter().find(|(d, _)| *d == new_doc).map(|(_, k)| *k) else {
        return false;
    };
    // Snapshot `old`'s origin before its realm is handed over to `new` (so non-active documents
    // like navigated-away about:blank iframes keep their true origin for `document.open()`).
    old.set_origin_key_override(Some(old.origin_key()));
    // Preserve cached BarProp objects and [SameObject] Window identities across initial about:blank Window reuse.
    *new.bar_props.borrow_mut() = old.bar_props.borrow().clone();
    new.set_same_object_id(old.same_object_id());
    old.set_adopted_into(new);
    old.window_keys.borrow_mut().retain(|(d, _)| *d != old_doc);
    for entry in new.window_keys.borrow_mut().iter_mut().filter(|(d, _)| *d == new_doc) {
        entry.1 = old_key;
    }
    {
        let mut dom = new.dom.borrow_mut();
        dom.set_document_window(old_doc, None);
        dom.forget_target(new_key);
        dom.set_document_window(new_doc, Some(old_key));
    }
    // The realm's helpers (made by install.js once) and roots go along.
    // `realm_disposed` then clears whatever is left on `old` for this realm:
    // a helper missing here is gone for the reused Window (without
    // `blob_parts`, every Blob and File it made was empty).
    if let Some(moved) = old.same_objects.borrow_mut().remove(&realm) {
        new.same_objects.borrow_mut().insert(realm, moved);
    }
    if let Some(moved) = old.window_listeners.borrow_mut().remove(&realm) {
        new.window_listeners.borrow_mut().insert(realm, moved);
    }
    for (from, to) in [
        (&old.window_holders, &new.window_holders),
        (&old.blob_parts, &new.blob_parts),
        (&old.encoding_helpers, &new.encoding_helpers),
        (&old.header_helpers, &new.header_helpers),
        (&old.url_params_helpers, &new.url_params_helpers),
        (&old.structured_clones, &new.structured_clones),
        (&old.define_properties, &new.define_properties),
        (&old.event_unforgeables, &new.event_unforgeables),
        (&old.document_unforgeables, &new.document_unforgeables),
    ] {
        let moved = from.borrow_mut().remove(&realm);
        if let Some(moved) = moved {
            to.borrow_mut().insert(realm, moved);
        }
    }
    mutation_observer::adopt_realm(old, new, realm);
    intersection_observer::adopt_realm(old, new, realm);
    xhr::adopt_realm(old, new, realm);
    true
}

fn install_page<'s>(scope: &Scope<'s>, page: Rc<PageDom>) -> JsResult<Object<'s>> {
    if page.is_disposed() {
        return Err(pyro_js::JsError::ContextDestroyed);
    }
    let realm = scope.realm();
    page.register_realm(&realm);
    if let Some(define) =
        scope.global().get_atom("Object")?.as_object().map(|o| o.get_atom("defineProperty")).transpose()?
    {
        page.define_properties.borrow_mut().insert(scope.realm_id(), pyro_js::Persistent::new(scope, define));
    }
    // Document named properties (`document.formName`): the engine drops its
    // caches of a name when an element that may be named it appears.
    let names = scope.impure_names();
    page.dom.borrow_mut().set_named_item_hook(Some(Rc::new(move |name: &str| names.announce(name))));
    install_listener_connected_hook(&page);
    xhr::install(scope, &page)?;
    realm.set_embedder(page.clone());
    cookie_store::bind_environment(scope, &page)?;
    cookie_store::events::install_window(scope, &page);
    realm.set_named_properties(Rc::new(window::WindowNamedProperties(page.clone())));
    realm.set_unhandled_rejection_handler(event::dispatch_unhandled_rejection);
    realm.set_rejection_hooks(event::REJECTION_HOOKS);
    let helpers = install_helpers(scope)?;
    // highlights.js's pristine primitives: it is made on first use, after page script ran.
    scope.keep_value("highlight primitives", helpers.get_atom("highlightPrimitives")?);
    // rtc_peer_connection.js's pristine FinalizationRegistry, for the same reason.
    scope.keep_value("rtc primitives", helpers.get_atom("rtcPrimitives")?);
    scope.keep_value("dataset proxy", helpers.get_atom("datasetProxy")?);
    // The pristine intrinsics every lazily made module gets as its second argument (lazy_module.rs).
    scope.keep_value(lazy_module::INTRINSICS, helpers.get_atom("intrinsics")?);
    scope.keep_value("anim group classes", helpers.get_atom("animGroupClasses")?);
    file::install(scope, helpers.get_atom("blobParts")?)?;
    mutation_observer::install(scope, &page, helpers.get_atom("mutationOptions")?)?;
    intersection_observer::install(scope, &page, helpers.get_atom("intersection")?)?;
    encoding::install(scope, helpers.get_atom("encoding")?)?;
    headers::install(scope, helpers.get_atom("headers")?)?;
    scope.after_populate::<css::CssFontFeatureValuesMap>(helpers.get_atom("fontFeatureMap")?.as_object().expect("font feature map hook"))?;
    scope.after_populate::<media_source::MediaSource>(
        helpers.get_atom("mediaSourceStatics")?.as_object().expect("MediaSource constructor hook"),
    )?;
    url_search_params::install(scope, helpers.get_atom("urlSearchParams")?)?;
    form_data::install(scope, helpers.get_atom("formData")?)?;
    storage::install(scope, helpers.get_atom("storage")?)?;
    scope.after_populate::<perf::event::EventCounts>(
        helpers.get_atom("eventCountsPopulated")?.as_object().expect("EventCounts hook"),
    )?;
    internals::install(scope, helpers.get_atom("customStateSet")?)?;
    fetch::install(scope)?;
    fetch::install_wasm_streaming(scope, helpers.get_atom("wasmStreaming")?)?;
    structured_clone::install(scope, &page, helpers.get_atom("structuredClone")?)?;
    secure_context::hide_if_insecure(scope, &page)?;
    window::apply_compatibility_mode(scope, &page)?;
    if secure_context::secure(scope, &page) {
        cookie_store::exposure::install(scope, false)?;
        fetch_later::install(scope)?;
    }
    if page.max_touch_points() > 0 {
        handlers::define_touch_handlers(scope)?;
    }
    let global = scope.global();
    // A window's `document` and `window` ([LegacyUnforgeable]) never change:
    // they are the global's own constant attributes (not members of
    // Window.prototype, see `window::has_window_constants`), which read with
    // no callback and which compiled code holds as constants,
    // `window.document` included. The realm releases them when it is
    // disposed. `document` is made on its first read: its wrapper installs
    // the Document, Node and EventTarget interfaces, which a realm whose
    // script never reads it (an initial about:blank document, a blank
    // iframe, an isolated world) does not need. It is the document the
    // realm was installed for, whatever the page displays by then. Without
    // the patched JavaScriptCore the interface's getters serve them.
    // An initial about:blank Window that the frame's first same-origin
    // document may reuse (`rebind_window`) shows whichever document
    // its page has: an own accessor, as [LegacyUnforgeable] specifies.
    let document = page.document();
    if page.reusable_window() && window::has_window_constants() {
        let get = scope.function("get document", |s, _, _| {
            let page = target::page_of(s)?;
            Ok(node::wrap_node(s, &page, page.document())?.value())
        })?;
        let desc = scope.object();
        desc.set_atom("get", get.value())?;
        desc.set_atom("enumerable", scope.boolean(true))?;
        desc.set_atom("configurable", scope.boolean(false))?;
        let define =
            scope.global().get_atom("Object")?.as_object().map(|o| o.get_atom("defineProperty")).transpose()?;
        if let Some(define) = define.and_then(|d| d.as_object()) {
            define.call(None, &[global.value(), scope.string("document"), desc.value()])?;
        }
        scope.define_global_constant("window", global.value());
    } else {
        let make: pyro_js::LazyGlobalConstant = Rc::new(move |s: &Scope<'_>| window_document(s, document));
        if scope.define_lazy_global_constant("document", make) {
            scope.define_global_constant("window", global.value());
        }
    }
    // [Unscopable] members of ChildNode and ParentNode, defined with each
    // interface's members (install.js `unscopables`): reading
    // `Element.prototype` here would install Element, Node, Document and the
    // rest in every new realm.
    let unscopables = helpers.get_atom("unscopables")?;
    let unscopables = unscopables.as_object().expect("unscopables hooks");
    let hook = |i: u32| -> JsResult<pyro_js::Object<'_>> {
        unscopables.get_index(i)?.as_object().ok_or_else(|| pyro_js::JsError::Type("unscopables hook".into()))
    };
    scope.after_populate::<node::Element>(hook(0)?)?;
    scope.after_populate::<node::CharacterData>(hook(1)?)?;
    scope.after_populate::<node::DocumentType>(hook(2)?)?;
    scope.after_populate::<node::Document>(hook(3)?)?;
    scope.after_populate::<node::DocumentFragment>(hook(4)?)?;
    permissions_policy::install_iframe(scope, helpers.get_atom("iframePermissionsPolicy")?)?;
    Ok(helpers)
}

/// The value of a window's `document` constant, made on its first read: the
/// wrapper of `document`, the page's document when the realm was installed.
fn window_document<'s>(scope: &Scope<'s>, document: pyro_dom::NodeId) -> JsResult<Value<'s>> {
    let page = target::page_of(scope)?;
    Ok(node::wrap_node(scope, &page, document)?.value())
}

/// Resolves a JS value to its native node (CDP DOM.describeNode etc.).
pub fn node_from_value(scope: &Scope<'_>, value: Value<'_>) -> Option<(Rc<PageDom>, pyro_dom::NodeId)> {
    let n = scope.unwrap::<node::Node>(value)?;
    Some((n.page().clone(), n.id))
}

/// Starts the one-time system font scan on a background thread so it overlaps
/// with the first stylesheet/image/font fetch without raising idle or DOM-only RSS.
pub fn prewarm_fonts_async() {
    pyro_canvas::fonts::prewarm_async();
}
