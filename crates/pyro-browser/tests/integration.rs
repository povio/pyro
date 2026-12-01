//! Integration tests, linked into one binary: each test executable links the
//! whole engine (and is re-signed on macOS), so one per file made `cargo test`
//! mostly link time. Add new test files as modules here.

mod bindings;
mod cache_disabled;
mod child_frame_network;
mod child_frames;
mod client_hints_clipboard_policy;
mod constructable_stylesheets;
mod context_close;
mod csp_embedded;
mod csp_inherit;
mod integrity_policy;
mod css_declarations;
mod cssom_and_attributes;
mod custom_elements_parser;
mod dbsc_initiators;
mod detached_frame_script;
mod digital_credentials;
mod document_write;
mod error_events;
mod event_realms;
mod events_gc_review;
mod extra_headers;
mod fedcm_isolation;
mod fetch;
mod frame_window_identity;
mod file_urls;
mod frame_focus;
mod geometry_utils_frames;
mod has_state;
mod scope_move;
mod history_rewrite;
mod images;
mod link_fragment;
mod loaf_cost;
mod loading;
mod media;
mod media_decoding;
mod media_http;
mod messaging;
mod microtask_species;
mod named_access;
mod navigation_api;
mod navigation_intercept_origin;
mod navigation_lifecycle;
mod navigation_supersession;
mod navigation_tasks;
mod network_delivery;
mod network_idle;
mod node_realms;
mod own_names_review;
mod paint_timing;
mod performance_timeline;
mod popups;
mod presentation;
mod preload_scanner;
mod prerender;
mod referrer;
mod referrer_policy;
mod remote_ordering;
mod resource_timing;
mod rtc_connection_cap;
mod runloop_idle_finalization;
mod script_inserted;
mod selection_pointer_timing;
mod service_worker;
mod static_plaintext;
mod storage_events;
mod style_load;
mod promise_rejections;
mod stylesheets;
mod stylesheets_http;
mod streams_realms;
mod subresources;
mod tls_sessions;
mod user_agent;
mod viewport;
mod web_animations;
mod xml_script_order;

/// Loads nothing: the pages' sub-resources come from the loader.
struct NoFetch;
impl pyro_render::Fetcher for NoFetch {
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err(format!("{url}: offline")));
    }
}

/// A browser thread whose pages are styled and laid out by Blitz, as the
/// binary's are (pyro-cdp installs the same on its threads).
pub(crate) fn browser_thread() -> Result<pyro_browser::BrowserThread, pyro_js::JsError> {
    pyro_layout::install(std::sync::Arc::new(NoFetch));
    pyro_browser::BrowserThread::new()
}

/// `autotests = false` means a file in tests/ that is neither a module here nor
/// its own `[[test]]` target would silently never run.
#[test]
fn every_test_file_is_built() {
    let root = include_str!("integration.rs");
    let manifest = include_str!("../Cargo.toml");
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let Some(module) = name.strip_suffix(".rs") else { continue };
        assert!(
            name == "integration.rs"
                || root.contains(&format!("mod {module};"))
                || manifest.contains(&format!("path = \"tests/{name}\"")),
            "tests/{name} is not built: add `mod {module};` to tests/integration.rs"
        );
    }
}
