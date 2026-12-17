//! `<link rel=modulepreload>` and `<link rel=preload>`: the resource is
//! fetched through the page's loader (so it lands in the context's HTTP
//! cache for the import or request that follows) and the link gets `load`
//! or `error`. Vite's preload helper awaits those events before running a
//! dynamic `import()`; without them a lazily loaded chunk never loads.
//!
//! A modulepreload also keeps the module's source per document, the way
//! Chromium's preload fills the module map: an `import()` (or a second
//! modulepreload) of that URL takes it from there instead of requesting it
//! again, waiting for the preload when it is still in flight. The import
//! takes the source itself: the engine's module map has the module from
//! then on, so the document keeps no second copy (a mid-size SPA's chunks
//! are megabytes of text), only a marker that answers a later modulepreload
//! of the URL without a request.
//!
//! The other preloads (`as=script|style|image|font`, from a `<link>` or a `Link` header) are kept per document too (HTML "consume a preloaded resource"): the first later
//! request of the same shape (URL, destination, CORS mode, credentials, referrer) made through the
//! document's loader (a `<script>`, `<link rel=stylesheet>`, `<img>`) takes the response, waiting
//! for the preload while it is in flight, instead of making a second request. Like Chrome, the
//! consumer gets no Resource Timing entry of its own, and the response is used whatever its
//! cache headers say (an uncacheable one would be fetched twice otherwise). An unconsumed
//! response stays until the document goes, at most [`MAX_PRELOADED_BYTES`] of them.
//!
//! `<link rel=prefetch>` is a low-priority fetch into the HTTP cache too (destination "",
//! initiator "prefetch": CSP checks it against `default-src`, or any fetch directive that allows
//! it, as Chrome), with the link's nonce and CORS mode. The link gets `load` for any response
//! (a 404 too, as Chrome) and `error` for a network error or a CSP block; a blocked prefetch
//! still gets a Resource Timing entry, with nothing transferred, as Chrome's. One fetch per URL
//! per document: a link of a URL already prefetched (or prefetching) takes that fetch's outcome.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use pyro_dom::NodeId;
use pyro_runtime::TaskSource;

use crate::frames::FrameKey;
use crate::loader::ScriptFetch;
use crate::{Browser, FetchRequest, ResourceKind};

/// Links fetched (or being fetched) per document: node → URL.
#[derive(Default)]
pub(crate) struct Preloads {
    entries: HashMap<NodeId, String>,
    /// URLs already preloaded in this document (dedup duplicate `<link rel=preload>`
    /// ResourceTiming entries when e.g. `head.innerHTML += ...` re-parses `<head>`).
    seen_urls: std::collections::HashSet<String>,
    /// Module sources fetched (or being fetched) by preload or import: (URL, module type) → source.
    modules: HashMap<(String, pyro_js::ModuleType), ModuleEntry>,
    /// Integrity metadata recorded when a `<link rel="modulepreload">` created a module entry.
    module_integrity: HashMap<(String, pyro_js::ModuleType), Option<String>>,
    /// `blob:` URL entries captured synchronously when `<link rel=preload|modulepreload|prefetch>`
    /// was inserted, only held for the synchronous `build_request` call inside `preload_event`.
    pending_blobs: HashMap<String, (bytes::Bytes, String)>,
    /// The fetch options of scripts for the modules they import (HTML "descendant script fetch
    /// options"), by script URL or inline module script identity.
    module_options: HashMap<String, ModuleFetchOptions>,
    /// The nonce of the document's inline scripts, for the `import()`s the engine reports with
    /// the document (or its base) URL as their referrer: an inline classic or module script's,
    /// and a string compilation's (`eval`, `Function`, a `setTimeout` string). They can only be
    /// attributed to the inline scripts as a whole ([`InlineNonce`]).
    inline_nonce: InlineNonce,
    /// `<link rel=prefetch>` fetches by URL.
    prefetches: HashMap<String, PrefetchEntry>,
    /// Compression dictionary fetches waiting for the document's load event.
    dictionaries: Vec<DeferredFetch>,
    /// The response URL (after redirects) of each classic script fetched at another URL: the
    /// script's base URL, which `import()` in it resolves against (HTML "fetch a classic script").
    script_responses: HashMap<String, String>,
    /// Preload fetches (in flight or complete) no request has taken yet, by request shape.
    fetched: Vec<(crate::speculate::Shape, Rc<RefCell<PreloadSlot>>)>,
    /// The URLs of `fetched` with their counts: a request of another URL (nearly every one) is
    /// told apart without building its shape.
    fetched_urls: HashMap<String, u32>,
    /// Bytes of the responses in `fetched`.
    fetched_bytes: usize,
    /// HTML import map `"integrity"` entries (resolved URL -> integrity metadata string).
    import_map_integrity: HashMap<String, String>,
    /// Consecutive parser-inserted `<script type="importmap">` entries buffered until the next
    /// script executes so adjacent maps can be merged into one JSC registration with properly
    /// sorted scopes.
    pending_import_maps: Vec<(String, String)>,
    /// In-flight HTTP `Link:` header fetches (`rel=stylesheet` / `rel=icon`) that delay `load`.
    pub(crate) pending_headers: usize,
}

/// A preload's response for the one request that takes it ([`Browser::fetch_preload`]).
#[derive(Default)]
struct PreloadSlot {
    /// The fetch outcome, once the fetch completed and nothing waited for it.
    result: Option<Result<crate::Resource, String>>,
    /// The request that took the in-flight fetch: it gets the response when it arrives.
    waiter: Option<crate::loader::FetchDone>,
    /// A request took the fetch (while pending); the entry leaves the table when it completes.
    consumed: bool,
    /// Duplicate preloads of this shape (a `Link` header's and a `<link>`'s) that wait for the
    /// outcome of this fetch instead of making their own.
    followers: Vec<crate::loader::FetchDone>,
    /// The document's service worker controller epoch when the fetch started: another controller
    /// (`clients.claim()`) would have answered it differently, so the response is not reused.
    epoch: u32,
    /// Started from an HTTP 103 Early Hints response: matched by (URL, kind, CORS, credentials)
    /// without requiring exact referrer/policy match, and allowed under final document CSP if
    /// the document's CSP permits the request.
    early_hints: bool,
    /// The preload's `integrity` metadata (`None` / empty when none).
    integrity: Option<String>,
    /// Whether the preload was fetched in CORS mode (for SRI opacity check).
    cors: bool,
    /// Tracking ID in `PageNav::speculations` (`performance.getSpeculations().preloads`).
    speculation_id: Option<u64>,
}

/// Pending HTTP 103 Early Hints preloads and timing entries for an in-flight navigation.
#[derive(Default)]
pub(crate) struct EarlyHintsBundle {
    pub(crate) coep: pyro_net::EmbedderPolicy,
    pub(crate) preloads: Preloads,
    pub(crate) timing_reports: Vec<pyro_webapi::resource_timing::FetchReport>,
    pub(crate) committed_dom: Option<Rc<pyro_webapi::PageDom>>,
    pub(crate) speculation_preconnects: Vec<(String, Option<String>)>,
    pub(crate) speculation_preloads: Vec<(u64, String, String, Option<String>)>,
    next_speculation_id: u64,
}

fn preload_integrity_matches(preload: Option<&str>, consumer: Option<&str>) -> bool {
    let Some(consumer) = consumer.filter(|v| !pyro_webapi::sri::is_empty(v)) else {
        return true;
    };
    let Some(preload) = preload.filter(|v| !pyro_webapi::sri::is_empty(v)) else {
        return false;
    };
    pyro_webapi::sri::same_metadata(preload, consumer)
}

fn preload_duplicate_integrity_matches(a: Option<&str>, b: Option<&str>) -> bool {
    match (a.filter(|v| !pyro_webapi::sri::is_empty(v)), b.filter(|v| !pyro_webapi::sri::is_empty(v))) {
        (None, None) => true,
        (Some(a), Some(b)) => pyro_webapi::sri::same_metadata(a, b),
        _ => false,
    }
}

impl Preloads {
    /// Whether a preload of `url` is kept or in flight, for a request that no element made to
    /// leave it to the element ([`Browser::claim_preload`]).
    pub(crate) fn holds(&self, url: &str) -> bool {
        self.fetched_urls.contains_key(url)
    }

    fn find_preload(
        &self,
        shape: &crate::speculate::Shape,
        consumer_integrity: Option<&str>,
    ) -> Option<(crate::speculate::Shape, Rc<RefCell<PreloadSlot>>)> {
        if !self.fetched_urls.contains_key(shape.url()) {
            return None;
        }
        self.fetched
            .iter()
            .find(|(k, v)| {
                let b = v.borrow();
                !b.early_hints
                    && k.matches_preload(shape)
                    && preload_integrity_matches(b.integrity.as_deref(), consumer_integrity)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
    }

    fn find_early_hints(
        &self,
        shape: &crate::speculate::Shape,
        consumer_integrity: Option<&str>,
    ) -> Option<(crate::speculate::Shape, Rc<RefCell<PreloadSlot>>)> {
        if !self.fetched_urls.contains_key(shape.url()) {
            return None;
        }
        self.fetched
            .iter()
            .find(|(k, v)| {
                let b = v.borrow();
                b.early_hints
                    && k.matches_early_hints(shape)
                    && preload_integrity_matches(b.integrity.as_deref(), consumer_integrity)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
    }

    fn add_fetched(&mut self, shape: crate::speculate::Shape, slot: Rc<RefCell<PreloadSlot>>) {
        *self.fetched_urls.entry(shape.url().to_owned()).or_default() += 1;
        self.fetched.push((shape, slot));
    }

    fn remove_fetched_slot(&mut self, slot: &Rc<RefCell<PreloadSlot>>) {
        let Some(pos) = self.fetched.iter().position(|(_, s)| Rc::ptr_eq(s, slot)) else {
            return;
        };
        let (shape, _) = self.fetched.remove(pos);
        if let Some(count) = self.fetched_urls.get_mut(shape.url()) {
            *count -= 1;
            if *count == 0 {
                self.fetched_urls.remove(shape.url());
            }
        }
    }
}

/// Preload responses kept per document at most (bytes of body).
const MAX_PRELOADED_BYTES: usize = 8 << 20;

/// A fetch started once the document has loaded.
type DeferredFetch = Box<dyn FnOnce(&mut Browser)>;

/// The link-values (RFC 8288) of the `Link` header `values`: each target as written, with the
/// text of its parameters (`; rel=preload; as=script`).
fn link_values<'a>(values: impl Iterator<Item = &'a str>) -> Vec<(&'a str, &'a str)> {
    let mut out = Vec::new();
    for value in values {
        let mut rest = value;
        loop {
            rest = rest.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
            let Some(after) = rest.strip_prefix('<') else { break };
            let Some(end) = after.find('>') else { break };
            let target = &after[..end];
            rest = &after[end + 1..];
            // The link's parameters, up to the next link-value (a quoted `,` stays in its value).
            let mut quoted = false;
            let split = rest.char_indices().find(|&(_, c)| {
                if c == '"' {
                    quoted = !quoted;
                }
                c == ',' && !quoted
            });
            let (params, next) = match split {
                Some((i, _)) => (&rest[..i], &rest[i..]),
                None => (rest, ""),
            };
            rest = next;
            out.push((target, params));
        }
    }
    out
}

/// The value of parameter `name` among a link's `params` (unquoted), the first one.
fn link_param<'a>(params: &'a str, name: &str) -> Option<&'a str> {
    params.split(';').find_map(|p| {
        let (n, v) = p.split_once('=')?;
        n.trim().eq_ignore_ascii_case(name).then(|| v.trim().trim_matches('"'))
    })
}

/// The resolved URLs of a document response's `Link` header values with the
/// `compression-dictionary` relation (RFC 8288 link-values; others are skipped).
pub(crate) fn compression_dictionary_links<'a>(values: impl Iterator<Item = &'a str>, base: &url::Url) -> Vec<String> {
    let mut out = Vec::new();
    for (target, params) in link_values(values) {
        let dictionary = link_param(params, "rel")
            .is_some_and(|rel| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case("compression-dictionary")));
        if dictionary {
            if let Ok(url) = base.join(target.trim()) {
                out.push(url.to_string());
            }
        }
    }
    out
}

/// A parameter that may be a bare flag (`; crossorigin`): its value, empty for the flag.
fn link_param_or_flag<'a>(params: &'a str, name: &str) -> Option<&'a str> {
    params.split(';').find_map(|p| {
        let p = p.trim();
        match p.split_once('=') {
            Some((n, v)) => n.trim().eq_ignore_ascii_case(name).then(|| v.trim().trim_matches('"')),
            None => p.eq_ignore_ascii_case(name).then_some(""),
        }
    })
}

/// A `Link` response header's `preload`, `modulepreload` or `prefetch` link: the fetch the
/// document starts before it parses anything. What a `<link>` element's attributes decide
/// (`media`, `imagesrcset`, `imagesizes`) is decided when the fetch starts, against the document's
/// viewport ([`Browser::link_headers`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkFetch {
    /// The link's target as written (none: only an `imagesrcset` names the image).
    pub href: Option<String>,
    /// The response URL the target (and the srcset's URLs) resolve against.
    pub base: String,
    pub kind: ResourceKind,
    pub crossorigin: Option<String>,
    pub media: Option<String>,
    pub srcset: Option<String>,
    pub sizes: Option<String>,
    pub integrity: Option<String>,
    pub nonce: Option<String>,
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    pub module: Option<pyro_js::ModuleType>,
    pub is_preconnect: bool,
    pub preload_as: Option<String>,
}

fn modulepreload_type(as_: Option<&str>) -> Option<pyro_js::ModuleType> {
    let Some(as_) = as_.filter(|a| !a.is_empty()) else {
        return Some(pyro_js::ModuleType::JavaScript);
    };
    if as_.eq_ignore_ascii_case("json") {
        return Some(pyro_js::ModuleType::Json);
    }
    if as_.eq_ignore_ascii_case("style") {
        return Some(pyro_js::ModuleType::Css);
    }
    if as_.eq_ignore_ascii_case("text") {
        return Some(pyro_js::ModuleType::Text);
    }
    if matches!(
        as_.to_ascii_lowercase().as_str(),
        "audio"
            | "document"
            | "embed"
            | "fetch"
            | "font"
            | "frame"
            | "iframe"
            | "image"
            | "manifest"
            | "object"
            | "report"
            | "track"
            | "video"
            | "webidentity"
            | "xslt"
    ) {
        return None;
    }
    Some(pyro_js::ModuleType::JavaScript)
}

/// The destination a `rel=preload`'s `as` names (HTML "preload": the `as` keywords, matched ASCII
/// case-insensitively, so U+017F `ſcript` is no keyword). `None`: the empty or an unsupported
/// destination, for which HTML says "return" before fetching anything and Chrome fetches nothing
/// (and fires no event); `audio`, `video`, `object`, `iframe`, `worklet`, `json` and `document`
/// are not destinations a preload fetches here.
pub(crate) fn preload_destination(as_: Option<&str>) -> Option<ResourceKind> {
    const DESTINATIONS: [(&str, ResourceKind); 6] = [
        ("script", ResourceKind::Script),
        ("style", ResourceKind::Stylesheet),
        // Sec-Fetch-Dest font, track and "" (empty).
        ("font", ResourceKind::Font),
        ("track", ResourceKind::Track),
        ("fetch", ResourceKind::Fetch),
        ("image", ResourceKind::Image),
    ];
    let as_ = as_?;
    DESTINATIONS.iter().find(|(keyword, _)| as_.eq_ignore_ascii_case(keyword)).map(|&(_, kind)| kind)
}

/// The `Sec-Fetch-Dest` destination a `<link rel=prefetch>`'s `as` attribute names, if supported.
fn prefetch_destination(as_: Option<&str>) -> Option<pyro_net::Destination> {
    let as_ = as_?.trim();
    const DESTINATIONS: [(&str, pyro_net::Destination); 16] = [
        ("audio", pyro_net::Destination::Audio),
        ("audioworklet", pyro_net::Destination::AudioWorklet),
        ("document", pyro_net::Destination::Document),
        ("embed", pyro_net::Destination::Embed),
        ("fetch", pyro_net::Destination::Fetch),
        ("font", pyro_net::Destination::Font),
        ("image", pyro_net::Destination::Image),
        ("object", pyro_net::Destination::Object),
        ("paintworklet", pyro_net::Destination::PaintWorklet),
        ("script", pyro_net::Destination::Script),
        ("serviceworker", pyro_net::Destination::ServiceWorker),
        ("sharedworker", pyro_net::Destination::SharedWorker),
        ("style", pyro_net::Destination::Style),
        ("track", pyro_net::Destination::Track),
        ("video", pyro_net::Destination::Video),
        ("worker", pyro_net::Destination::Worker),
    ];
    DESTINATIONS.iter().find(|(keyword, _)| as_.eq_ignore_ascii_case(keyword)).map(|&(_, dest)| dest)
}

/// HTML "preload" step "If options's type is not the empty string and the user agent does not
/// support it, then return": whether a preload of destination `kind` whose `type` attribute is
/// `type_attr` is fetched. Only the attribute is checked (an `image/png` preload of an SVG still
/// fetches); a `type` that is not a MIME type the destination handles fires neither `load` nor
/// `error`, as Chrome's.
pub(crate) fn preload_type_supported(kind: ResourceKind, type_attr: Option<&str>) -> bool {
    let Some(type_attr) = type_attr.map(str::trim).filter(|t| !t.is_empty()) else { return true };
    let essence = pyro_net::parse_content_type(type_attr).0;
    match kind {
        ResourceKind::Script => pyro_net::is_javascript_mime(&essence),
        ResourceKind::Stylesheet => essence == "text/css",
        ResourceKind::Track => essence == "text/vtt",
        ResourceKind::Image => matches!(
            essence.as_str(),
            "image/png"
                | "image/x-png"
                | "image/apng"
                | "image/jpeg"
                | "image/jpg"
                | "image/pjpeg"
                | "image/gif"
                | "image/webp"
                | "image/avif"
                | "image/jxl"
                | "image/svg+xml"
                | "image/bmp"
                | "image/x-ms-bmp"
                | "image/x-xbitmap"
                | "image/x-icon"
                | "image/vnd.microsoft.icon"
                | "image/ico"
        ),
        ResourceKind::Font => matches!(
            essence.as_str(),
            "font/ttf"
                | "font/otf"
                | "font/woff"
                | "font/woff2"
                | "font/sfnt"
                | "font/collection"
                | "application/font-woff"
                | "application/font-woff2"
                | "application/x-font-woff"
                | "application/x-font-ttf"
                | "application/x-font-truetype"
                | "application/x-font-opentype"
                | "application/x-font-otf"
                | "application/font-sfnt"
                | "application/vnd.ms-fontobject"
        ),
        // `as=fetch` takes any type, and the other kinds have no `type` check.
        _ => true,
    }
}

/// The fetches the `Link` header `values` of a document response (from `base`) ask for, in order
/// (`as=` picks a preload's destination as it does on a `<link>`; a preload whose `as` is missing
/// or is not a destination this browser fetches is not fetched, as Fetch says). A link of several
/// relations is fetched once, as a module preload before a preload before a prefetch; the same
/// fetch twice in one header is made once.
pub(crate) fn link_header_fetches<'a>(values: impl Iterator<Item = &'a str>, base: &url::Url) -> Vec<LinkFetch> {
    let mut out: Vec<LinkFetch> = Vec::new();
    for (target, params) in link_values(values) {
        let rel = link_param(params, "rel").unwrap_or_default();
        let has = |name: &str| rel.split_ascii_whitespace().any(|r| r.eq_ignore_ascii_case(name));
        if has("preconnect") {
            let href = Some(target.trim()).filter(|h| !h.is_empty()).map(str::to_owned);
            if let Some(href) = href {
                let link = LinkFetch {
                    href: Some(href),
                    base: base.to_string(),
                    kind: ResourceKind::Prefetch,
                    crossorigin: link_param_or_flag(params, "crossorigin").map(str::to_owned),
                    media: link_param(params, "media").map(str::to_owned),
                    srcset: None,
                    sizes: None,
                    integrity: None,
                    nonce: None,
                    referrer_policy: None,
                    module: None,
                    is_preconnect: true,
                    preload_as: None,
                };
                if !out.contains(&link) {
                    out.push(link);
                }
            }
        }
        let mut preload_as = None;
        let (kind, module) = if has("modulepreload") {
            let as_param = link_param(params, "as");
            let Some(ty) = modulepreload_type(as_param) else {
                continue;
            };
            if as_param.is_some_and(|a| {
                a.eq_ignore_ascii_case("worker")
                    || a.eq_ignore_ascii_case("sharedworker")
                    || a.eq_ignore_ascii_case("serviceworker")
            }) && base.join(target.trim()).ok().is_none_or(|u| u.origin() != base.origin())
            {
                continue;
            }
            (ResourceKind::ModuleScript, Some(ty))
        } else if has("preload") {
            let as_param = link_param(params, "as");
            match preload_destination(as_param) {
                Some(kind) if preload_type_supported(kind, link_param(params, "type")) => {
                    preload_as = as_param.map(|a| a.trim().to_ascii_lowercase());
                    (kind, None)
                }
                _ => continue,
            }
        } else if has("prefetch") {
            (ResourceKind::Prefetch, None)
        } else if has("preconnect") {
            (ResourceKind::Preconnect, None)
        } else if has("stylesheet") {
            (ResourceKind::Stylesheet, None)
        } else if has("icon") {
            (ResourceKind::Icon, None)
        } else {
            continue;
        };
        let srcset = link_param(params, "imagesrcset").filter(|_| kind == ResourceKind::Image && !has("modulepreload"));
        let href = Some(target.trim()).filter(|h| !h.is_empty()).map(str::to_owned);
        if href.is_none() && srcset.is_none() {
            continue;
        }
        let link = LinkFetch {
            href,
            base: base.to_string(),
            kind,
            crossorigin: link_param_or_flag(params, "crossorigin").map(str::to_owned),
            media: link_param(params, "media").map(str::to_owned),
            srcset: srcset.map(str::to_owned),
            sizes: link_param(params, "imagesizes").map(str::to_owned),
            integrity: link_param(params, "integrity").filter(|v| !pyro_webapi::sri::is_empty(v)).map(str::to_owned),
            nonce: link_param(params, "nonce").map(str::to_owned),
            referrer_policy: link_param(params, "referrerpolicy")
                .and_then(|v| pyro_net::ReferrerPolicy::from_attribute(Some(v))),
            module,
            is_preconnect: false,
            preload_as,
        };
        if !out.contains(&link) {
            out.push(link);
        }
    }
    out
}

/// Called with whether a prefetch succeeded (`load`) or not (`error`).
type PrefetchWaiter = Box<dyn FnOnce(&mut Browser, bool)>;

enum PrefetchEntry {
    /// In flight: the links waiting for its outcome.
    Pending(Vec<PrefetchWaiter>),
    /// Fetched: a later link of the URL loads at once. A failure is not kept (the next link
    /// fetches again).
    Done,
}

/// The one nonce of a document's inline scripts that ran (CSP): set by the first non-empty one,
/// cleared for good by a later different one (fail closed: no inline script vouches for an
/// `import()` then).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum InlineNonce {
    #[default]
    Unset,
    Set(String),
    Conflicting,
}

impl InlineNonce {
    /// An inline script with `nonce` (its element's, read from it; empty: none) runs.
    pub(crate) fn note(&mut self, nonce: &str) {
        if nonce.is_empty() {
            return;
        }
        match self {
            InlineNonce::Unset => *self = InlineNonce::Set(nonce.to_owned()),
            InlineNonce::Set(known) if known != nonce => *self = InlineNonce::Conflicting,
            InlineNonce::Set(_) | InlineNonce::Conflicting => {}
        }
    }

    /// The nonce, while every nonced inline script that ran had it.
    pub(crate) fn get(&self) -> Option<&str> {
        match self {
            InlineNonce::Set(nonce) => Some(nonce),
            InlineNonce::Unset | InlineNonce::Conflicting => None,
        }
    }
}

/// What a script hands the module fetches it starts (its static imports, `import()`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModuleFetchOptions {
    /// `None`: the document's policy.
    pub referrer_policy: Option<pyro_net::ReferrerPolicy>,
    /// `None`: "same-origin".
    pub credentials: Option<pyro_net::Credentials>,
    /// The cryptographic nonce of the script element the options came from (HTML "descendant
    /// script fetch options"): CSP checks the imports with it. Only a script element's options
    /// set it, read from the element; `None` for anything else (an event handler's or a
    /// `javascript:` URL's `import()` has no script element), and when two elements registered
    /// options under one key with different nonces.
    pub nonce: Option<String>,
}

/// Scripts' fetch options kept per document, at most.
const MAX_MODULE_OPTIONS: usize = 4096;

impl Preloads {
    /// The fetch options of the script `key` names, when known.
    pub(crate) fn module_options(&self, key: &str) -> Option<ModuleFetchOptions> {
        self.module_options.get(key).cloned()
    }

    /// A script element's own options (its `crossorigin` and `referrerpolicy`).
    pub(crate) fn set_module_options(&mut self, key: String, mut options: ModuleFetchOptions) {
        if options == ModuleFetchOptions::default() && !self.module_options.contains_key(&key) {
            return;
        }
        // Two elements of one URL with different nonces: neither is the imports' (fail closed).
        if let Some(previous) = self.module_options.get(&key) {
            if previous.nonce.is_some() && previous.nonce != options.nonce {
                options.nonce = None;
            }
        }
        if self.module_options.len() < MAX_MODULE_OPTIONS || self.module_options.contains_key(&key) {
            self.module_options.insert(key, options);
        }
    }

    /// An inline script of the document with `nonce` ran ([`InlineNonce::note`]).
    pub(crate) fn note_inline_nonce(&mut self, nonce: &str) {
        self.inline_nonce.note(nonce);
    }

    /// The nonce of the document's inline scripts ([`InlineNonce::get`]).
    pub(crate) fn inline_nonce(&self) -> Option<&str> {
        self.inline_nonce.get()
    }

    /// An imported module's options: its importer's, unless it has its own already.
    pub(crate) fn inherit_module_options(&mut self, key: String, options: ModuleFetchOptions) {
        if self.module_options.len() < MAX_MODULE_OPTIONS {
            self.module_options.entry(key).or_insert(options);
        }
    }

    /// Notes that the classic script requested at `request` was answered at `response`.
    pub(crate) fn note_script_response(&mut self, request: &str, response: &str) {
        let with_frag;
        let response = match (request.split_once('#'), response.contains('#')) {
            (Some((_, frag)), false) => {
                with_frag = format!("{response}#{frag}");
                &with_frag
            }
            _ => response,
        };
        if request != response && (self.script_responses.len() < MAX_MODULE_OPTIONS || self.script_responses.contains_key(request)) {
            self.script_responses.insert(request.to_owned(), response.to_owned());
        }
    }

    /// The URL the classic script requested at `request` was answered at, when it differs.
    pub(crate) fn script_response_url(&self, request: &str) -> Option<String> {
        self.script_responses.get(request).cloned()
    }

    /// Parses and merges the `"integrity"` map of a `<script type="importmap">` into the
    /// document's import-map integrity table (HTML "parse an import map string" / "merge existing
    /// and new import maps").
    pub(crate) fn merge_import_map_integrity(&mut self, source: &str, base: &str) {
        let Ok(serde_json::Value::Object(root)) = serde_json::from_str::<serde_json::Value>(source) else {
            return;
        };
        let Some(serde_json::Value::Object(integrity)) = root.get("integrity") else {
            return;
        };
        let base_url = url::Url::parse(base).ok();
        for (raw_key, raw_val) in integrity {
            let serde_json::Value::String(val) = raw_val else { continue };
            let resolved = if let Ok(u) = url::Url::parse(raw_key) {
                Some(u)
            } else if raw_key.starts_with('/') || raw_key.starts_with("./") || raw_key.starts_with("../") {
                base_url.as_ref().and_then(|b| b.join(raw_key).ok())
            } else {
                None
            };
            if let Some(u) = resolved {
                self.import_map_integrity.entry(u.to_string()).or_insert_with(|| val.clone());
            }
        }
    }

    pub(crate) fn import_map_integrity(&self, url: &str) -> Option<String> {
        self.import_map_integrity.get(url).cloned()
    }

    pub(crate) fn push_pending_import_map(&mut self, source: String, base: String) {
        self.pending_import_maps.push((source, base));
    }

    pub(crate) fn take_pending_import_maps(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.pending_import_maps)
    }

    pub(crate) fn has_module(&self, url: &str, module: pyro_js::ModuleType) -> bool {
        self.modules.contains_key(&(url.to_owned(), module))
    }

    pub(crate) fn module_integrity(&self, url: &str, module: pyro_js::ModuleType) -> Option<&Option<String>> {
        self.module_integrity.get(&(url.to_owned(), module))
    }

    pub(crate) fn has_fetched_url(&self, url: &str) -> bool {
        self.fetched_urls.contains_key(url)
    }

    pub(crate) fn pending_blob(&self, url: &str) -> Option<(bytes::Bytes, String)> {
        self.pending_blobs.get(url).cloned()
    }

    /// HTML "fetch a single module script": a module response's `Referrer-Policy` becomes the
    /// referrer policy of the modules it imports.
    pub(crate) fn note_module_referrer_policy(&mut self, key: String, policy: pyro_net::ReferrerPolicy) {
        if self.module_options.len() < MAX_MODULE_OPTIONS || self.module_options.contains_key(&key) {
            self.module_options.entry(key).or_default().referrer_policy = Some(policy);
        }
    }
}

/// Called with the preloaded module's source, or the fetch error.
pub(crate) type ModuleWaiter = Box<dyn FnOnce(&mut Browser, Result<String, String>)>;

enum ModuleEntry {
    /// The waiters, each with whether it imports the module (else it is a
    /// modulepreload link waiting for its `load` event).
    Pending(Vec<(ModuleWaiter, bool)>),
    /// Fetched, not imported yet.
    Done(String),
    /// Fetched and imported: the engine's module map has the module, and
    /// the document keeps no source. A later modulepreload link of the URL
    /// loads at once, as one answered from the module map; an import (the
    /// engine asks only for a module it does not have) requests it.
    Imported,
}

/// Preloads started per document, at most (a page's own chunks number far fewer).
const MAX_PRELOADS: usize = 2048;

impl Browser {
    /// Imports and modulepreloads share one document fetch, regardless of which starts first.
    /// `opts`: the fetch's referrer and referrer policy (its importer's); the first request of a
    /// URL fetches it with its own.
    pub(crate) fn fetch_imported_module(
        &mut self,
        page: FrameKey,
        url: String,
        opts: ScriptFetch,
        waiter: ModuleWaiter,
    ) {
        // Integrity Policy: an import is a script request of its own (destination `script`, CORS), whatever
        // the module map already holds. A preload that was fetched, or one that carried a valid hash, is
        // not the importer's metadata, so the policy is asked here, before the map is read.
        let mut opts = opts;
        let module_type = opts.module.unwrap_or(pyro_js::ModuleType::JavaScript);
        let key = (url.clone(), module_type);
        let document = self.doc(page).and_then(|p| p.main_frame.page_dom.clone());
        if !matches!(module_type, pyro_js::ModuleType::Json | pyro_js::ModuleType::Css) {
            if let Some(bindings) = document {
                let metadata = opts.integrity.as_deref().unwrap_or_default();
                let in_map = self.doc(page).is_some_and(|d| d.preloads.modules.contains_key(&key));
                if pyro_webapi::integrity_policy::blocks_import(&bindings, &url, metadata, in_map) {
                    let error = format!(
                        "Integrity Policy: the module '{url}' has no valid integrity metadata and was blocked."
                    );
                    self.scheduler().post(TaskSource::Networking, move |b| waiter(b, Err(error)));
                    return;
                }
                opts.integrity_policy_checked = true;
            }
        }
        let Some(waiter) = self.preloaded_module_for(page, &key, waiter, true) else { return };
        let Some(mut doc) = self.doc_mut(page) else {
            self.fetch_script(page, url, ResourceKind::ModuleScript, opts, waiter);
            return;
        };
        let bindings = doc.main_frame.page_dom.clone();
        let document = bindings.as_ref().map(|bindings| bindings.document());
        let loader = doc.main_frame.loader_id.clone();
        doc.preloads.modules.insert(key.clone(), ModuleEntry::Pending(Vec::new()));
        drop(doc);
        self.fetch_script(page, url.clone(), ResourceKind::ModuleScript, opts, move |browser, result| {
            if browser.doc(page).is_none_or(|doc| doc.main_frame.loader_id != loader)
                || bindings
                    .as_ref()
                    .is_some_and(|bindings| bindings.is_disposed() || Some(bindings.document()) != document)
            {
                waiter(browser, result);
                return;
            }
            if let Some(mut doc) = browser.doc_mut(page) {
                match doc.preloads.modules.get_mut(&key) {
                    Some(ModuleEntry::Pending(waiters)) => waiters.insert(0, (waiter, true)),
                    _ => {
                        doc.preloads.modules.insert(key.clone(), ModuleEntry::Pending(vec![(waiter, true)]));
                    }
                }
            }
            browser.module_preloaded(page, &key, result);
        });
    }

    /// The shared module map for an importer (`import`), which takes
    /// the source out of the document, or for a modulepreload link, which
    /// only learns whether the fetch succeeded (its waiter gets an empty
    /// source).
    fn preloaded_module_for(
        &mut self,
        page: FrameKey,
        key: &(String, pyro_js::ModuleType),
        waiter: ModuleWaiter,
        import: bool,
    ) -> Option<ModuleWaiter> {
        let Some(mut doc) = self.doc_mut(page) else { return Some(waiter) };
        let source = match doc.preloads.modules.get_mut(key) {
            Some(ModuleEntry::Pending(waiters)) => {
                waiters.push((waiter, import));
                return None;
            }
            // A link: the module was fetched (and is kept, or imported).
            Some(ModuleEntry::Done(_) | ModuleEntry::Imported) if !import => String::new(),
            // The import takes the source and leaves the marker.
            Some(entry @ ModuleEntry::Done(_)) => {
                let ModuleEntry::Done(source) = std::mem::replace(entry, ModuleEntry::Imported) else {
                    unreachable!("matched Done")
                };
                source
            }
            Some(ModuleEntry::Imported) | None => return Some(waiter),
        };
        drop(doc);
        waiter(self, Ok(source));
        None
    }

    /// A modulepreload's fetch finished: wake what waited for it, and keep
    /// the source for an import when none took it.
    fn module_preloaded(&mut self, page: FrameKey, key: &(String, pyro_js::ModuleType), result: Result<String, String>) {
        let Some(mut doc) = self.doc_mut(page) else { return };
        let (key, waiters) = match doc.preloads.modules.remove_entry(key) {
            Some((key, ModuleEntry::Pending(waiters))) => (key, waiters),
            Some((key, ModuleEntry::Done(_) | ModuleEntry::Imported)) => (key, Vec::new()),
            None => (key.clone(), Vec::new()),
        };
        let last_import = waiters.iter().rposition(|(_, import)| *import);
        // What the importers get: the last one the source itself, the
        // others a copy. With none, the document keeps it.
        let mut source = match result {
            Ok(source) if last_import.is_none() => {
                doc.preloads.modules.insert(key, ModuleEntry::Done(source));
                Ok(None)
            }
            Ok(source) => {
                doc.preloads.modules.insert(key, ModuleEntry::Imported);
                Ok(Some(source))
            }
            // HTML does not keep a failed fetch in the module map: what
            // waited for this one fails, the next request fetches again.
            Err(e) => {
                doc.preloads.module_integrity.remove(&key);
                Err(e)
            }
        };
        drop(doc);
        for (i, (waiter, import)) in waiters.into_iter().enumerate() {
            let outcome = match &mut source {
                Err(e) => Err(e.clone()),
                Ok(_) if !import => Ok(String::new()),
                Ok(source) if Some(i) == last_import => Ok(source.take().unwrap_or_default()),
                Ok(source) => Ok(source.clone().unwrap_or_default()),
            };
            waiter(self, outcome);
        }
    }

    pub(crate) fn preload_event(&mut self, page: FrameKey, node: NodeId) {
        let Some(state) = self.doc(page) else { return };
        let Some(bindings) = state.main_frame.page_dom.clone() else { return };
        let frame = state.main_frame.clone();
        let config = {
            let dom = bindings.dom.borrow();
            let attr = |name| dom.get_attribute(node, name).ok().flatten().map(str::to_owned);
            let connected = dom.is_connected(node).unwrap_or(false);
            let rel = attr("rel").unwrap_or_default();
            let preconnect = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("preconnect"));
            if connected && preconnect {
                if let Some(href) = attr("href").filter(|v| !v.trim().is_empty()) {
                    let resolved = pyro_webapi::html::resolve_url(&dom, node, href.trim());
                    let parsed = url::Url::parse(&resolved).ok().or_else(|| {
                        let base = crate::loader::node_base_url(&dom, node).unwrap_or_else(|| frame.base_url.clone());
                        url::Url::parse(&base).ok()?.join(href.trim()).ok()
                    });
                    if let Some(parsed) = parsed.filter(|p| !pyro_net::is_potentially_dangling_markup(&href, p)) {
                        state.nav.record_preconnect(&parsed.to_string(), attr("crossorigin").as_deref(), false);
                    }
                }
            }
            let module = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("modulepreload"));
            let preload = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("preload"));
            let prefetch = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("prefetch"));
            let manifest = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("manifest"));
            let icon = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("icon"));
            let dictionary = rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("compression-dictionary"));
            (connected && (module || preload || prefetch || manifest || icon || dictionary))
                .then(|| {
                    // An image preload's source set chooses its URL as an `<img>`'s would (`imagesizes`
                    // the source size, the viewport's pixel ratio the density); no other link fetches
                    // from `imagesrcset`.
                    let image_preload =
                        preload && !module && attr("as").is_some_and(|a| a.eq_ignore_ascii_case("image"));
                    let srcset = attr("imagesrcset").filter(|_| image_preload).and_then(|s| image_source(&s, attr("imagesizes").as_deref(), &bindings.viewport(), attr("href").as_deref()));
                    let href = srcset.or_else(|| attr("href")).filter(|v| !v.trim().is_empty())?;
                    let resolved = pyro_webapi::html::resolve_url(&dom, node, href.trim());
                    let parsed = url::Url::parse(&resolved)
                        .ok()
                        .or_else(|| {
                            let base = crate::loader::node_base_url(&dom, node).unwrap_or_else(|| frame.base_url.clone());
                            url::Url::parse(&base).ok()?.join(href.trim()).ok()
                        })?;
                    if pyro_net::is_potentially_dangling_markup(&href, &parsed) {
                        return None;
                    }
                    let url = parsed.to_string();
                    let preload_as = if preload && !module {
                        attr("as").map(|a| a.trim().to_ascii_lowercase())
                    } else {
                        None
                    };
                    let kind = if module {
                        ResourceKind::ModuleScript
                    } else if icon && !preload && !prefetch && !manifest && !dictionary {
                        ResourceKind::Icon
                    } else if !preload {
                        ResourceKind::Prefetch
                    } else {
                        // An absent or unsupported `as`, or a `type` the destination does not
                        // handle, fetches nothing: no request, no `load`, no `error`.
                        let kind = preload_destination(attr("as").as_deref())?;
                        if !preload_type_supported(kind, attr("type").as_deref()) {
                            return None;
                        }
                        kind
                    };
                    let raw_integrity = attr("integrity");
                    let has_integrity_attr = raw_integrity.is_some();
                    let integrity = raw_integrity;
                    let referrer_policy = crate::loader::element_referrer_policy(&dom, node);
                    if (preload || module)
                        && attr("media").as_deref().is_some_and(|m| !m.trim().is_empty() && !pyro_dom::media::matches(m, &bindings.viewport()))
                    {
                        return None;
                    }
                    // A compression dictionary alone (not also a preload or prefetch).
                    let dictionary = dictionary && kind == ResourceKind::Prefetch && !prefetch;
                    // A modulepreload's `as` names its module type (HTML "modulepreload": json, style,
                    // text, script-like, or unknown `as` values fetch; other valid Fetch destinations
                    // fire an `error` event without fetching).
                    let module_type = if module {
                        Some(modulepreload_type(attr("as").as_deref()))
                    } else {
                        None
                    };
                    let prefetch_dest = (kind == ResourceKind::Prefetch && prefetch)
                        .then(|| prefetch_destination(attr("as").as_deref()))
                        .flatten();
                    Some((url, kind, attr("crossorigin"), integrity, has_integrity_attr, referrer_policy, dictionary, module_type, prefetch_dest, preload_as))
                })
                .flatten()
        };
        let current = state.preloads.entries.get(&node).cloned();
        drop(state);
        let Some((url, kind, crossorigin, integrity, has_integrity_attr, referrer_policy, dictionary, module_type, prefetch_dest, preload_as)) = config else {
            if let Some(mut doc) = self.doc_mut(page) {
                doc.preloads.entries.remove(&node);
            }
            return;
        };
        // What the link fetched: a dictionary's CORS settings are part of it (another one
        // fetches again), and a preload's `as` destination triggers a new fetch if changed.
        let fetched = if dictionary { format!("{url} {crossorigin:?}") } else { format!("{kind:?}:{module_type:?}:{url}") };
        if current.as_deref() == Some(fetched.as_str()) {
            return;
        }
        {
            let Some(mut doc) = self.doc_mut(page) else { return };
            if doc.preloads.entries.len() >= MAX_PRELOADS {
                return;
            }
            doc.preloads.entries.insert(node, fetched);
        }
        if bindings.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let hold = Rc::new(crate::loader::ResourceNode { dom: bindings.dom.clone(), node });
        let doc_id = bindings.document();
        let module_type = match module_type {
            Some(None) => {
                let (hold, bindings) = (hold.clone(), bindings.clone());
                self.scheduler().post(TaskSource::Networking, move |_| {
                    let _hold = hold;
                    if bindings.is_disposed() || bindings.document() != doc_id {
                        return;
                    }
                    pyro_webapi::lifecycle::resource_loaded(&bindings, node, false);
                });
                return;
            }
            Some(Some(ty)) => Some(ty),
            None => None,
        };
        let taken_blob = url.starts_with("blob:").then(|| bindings.take_preload_blob(node, &url)).flatten();
        if kind == ResourceKind::Prefetch {
            if let (Some(blob), Some(mut doc)) = (taken_blob, self.doc_mut(page)) {
                doc.preloads.pending_blobs.insert(url.clone(), blob);
            }
            let referrer = frame.navigation_referrer();
            let target = PrefetchTarget { node, hold, bindings, crossorigin, referrer_policy, referrer, prefetch_dest };
            if dictionary {
                self.dictionary_link(page, &frame, url.clone(), target);
            } else {
                self.prefetch_link(page, &frame, url.clone(), target);
            }
            if let Some(mut doc) = self.doc_mut(page) {
                doc.preloads.pending_blobs.remove(&url);
            }
            return;
        }
        let module = kind == ResourceKind::ModuleScript;
        let integrity = integrity.or_else(|| {
            (module && !has_integrity_attr)
                .then(|| self.doc(page).and_then(|p| p.preloads.import_map_integrity(&url)))
                .flatten()
        });
        // Integrity Policy: a modulepreload is a script request too (CORS), with the link's own metadata:
        // an unhashed one fails the link (`error`) and fills no module map entry.
        // (`as=json` and `as=style` modulepreloads have other destinations: not governed.)
        let script_module = module && matches!(module_type, Some(pyro_js::ModuleType::JavaScript));
        if script_module && pyro_webapi::integrity_policy::blocks_script(&bindings, &url, integrity.as_deref().unwrap_or_default(), true) {
            let (hold, bindings) = (hold.clone(), bindings.clone());
            self.scheduler().post(TaskSource::Networking, move |_| {
                let _hold = hold;
                if bindings.is_disposed() || bindings.document() != doc_id {
                    return;
                }
                pyro_webapi::lifecycle::resource_loaded(&bindings, node, false);
            });
            return;
        }
        if module {
            // The same module already preloaded (or preloading) in this
            // document: the link gets its event from that fetch.
            let mod_ty = module_type.unwrap_or(pyro_js::ModuleType::JavaScript);
            let key = (url.clone(), mod_ty);
            let (hold, bindings) = (hold.clone(), bindings.clone());
            let waiter: ModuleWaiter = Box::new(move |_: &mut Browser, result: Result<String, String>| {
                let _hold = hold;
                if bindings.is_disposed() || bindings.document() != doc_id {
                    return;
                }
                pyro_webapi::lifecycle::resource_loaded(&bindings, node, result.is_ok());
            });
            match self.preloaded_module_for(page, &key, waiter, false) {
                None => return,
                Some(waiter) => {
                    if let Some(mut doc) = self.doc_mut(page) {
                        doc.preloads.module_integrity.insert(key.clone(), integrity.clone());
                        doc.preloads.modules.insert(key, ModuleEntry::Pending(vec![(waiter, false)]));
                    }
                }
            }
        }
        let finish_url = url.clone();
        let finish_mod_ty = module_type.unwrap_or(pyro_js::ModuleType::JavaScript);
        let cors = module || crossorigin.is_some();
        let req_integrity = integrity.clone();
        let outcome_kind = kind;
        let preload_initiator = bindings.dom.borrow().resource_initiator(node).map(str::to_owned);
        let finish = move |b: &mut Browser, result: Result<crate::Resource, String>| {
            let _hold = hold;
            let result = preload_outcome(b, page, result, integrity.as_deref(), cors, module_type, outcome_kind);
            if bindings.is_disposed() || bindings.document() != doc_id {
                return;
            }
            if module {
                if module_type == Some(pyro_js::ModuleType::Css) {
                    if let Ok(ref text) = result {
                        let response_base = b
                            .doc(page)
                            .and_then(|p| p.preloads.script_response_url(&finish_url))
                            .unwrap_or_else(|| finish_url.clone());
                        pyro_webapi::css_modules::complete_css_module(
                            &bindings,
                            &finish_url,
                            text,
                            Some(&response_base),
                        );
                    }
                }
                // The link's own event comes through its waiter.
                b.module_preloaded(page, &(finish_url, finish_mod_ty), result);
            } else if outcome_kind != ResourceKind::Icon {
                pyro_webapi::lifecycle::resource_loaded(&bindings, node, result.is_ok());
            }
        };
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
            return;
        };
        let first_preload = self.doc_mut(page).map_or(true, |mut d| d.preloads.seen_urls.insert(url.clone()));
        let mut request = FetchRequest {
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
            page: page.page,
            referrer: frame.navigation_referrer(),
            referrer_policy,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin,
            initiator: first_preload.then_some(if module_type.is_some() {
                pyro_webapi::resource_timing::Initiator::Other
            } else {
                pyro_webapi::resource_timing::Initiator::Link
            }),
            module: module_type,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: req_integrity,
            initiator_url: preload_initiator,
        };
        let blob_key = taken_blob.as_ref().map(|_| request.url.clone());
        if let (Some(blob), Some(url_key), Some(mut doc)) = (taken_blob, blob_key.as_ref(), self.doc_mut(page)) {
            doc.preloads.pending_blobs.insert(url_key.clone(), blob);
        }
        // CSP for the preload's destination, with the link's nonce.
        let Some(finish) = self.element_csp_check(page, &mut request, node, Box::new(finish)) else {
            if let (Some(url_key), Some(mut doc)) = (blob_key, self.doc_mut(page)) {
                doc.preloads.pending_blobs.remove(&url_key);
            }
            return;
        };
        if let Some(cancel) = self.fetch_preload(page, &resource_loader, request, preload_as, finish) {
            cancel.disarm();
        }
        if let (Some(url_key), Some(mut doc)) = (blob_key, self.doc_mut(page)) {
            doc.preloads.pending_blobs.remove(&url_key);
        }
    }

    /// Fetches a preload as `fetch_document_resource` does, and keeps its response for the first
    /// request of the same shape ([`Preloads::fetched`]); `finish` (the link's `load` or `error`)
    /// still gets the outcome. Only the destinations an element request can take are kept.
    pub(crate) fn fetch_preload(
        &mut self,
        page: FrameKey,
        loader: &Rc<dyn crate::loader::ResourceLoader>,
        request: FetchRequest,
        preload_as: Option<String>,
        finish: crate::loader::FetchDone,
    ) -> Option<crate::loader::ResourceCancellation> {
        // The destinations whose consumers (`<script>`, `<link rel=stylesheet>`, `<img>`, a font
        // face) request through the document's loader; a fetch is requested by script.
        let kept = matches!(
            request.kind,
            ResourceKind::Script
                | ResourceKind::Stylesheet
                | ResourceKind::Image
                | ResourceKind::Font
                | ResourceKind::Fetch
        );
        let shape = if kept && !self.preload_governed(page, &request) { crate::speculate::Shape::of(self, &request) } else { None };
        let Some(shape) = shape else {
            if let (Some(as_attr), Some(doc)) = (preload_as, self.doc(page)) {
                doc.nav.record_preload(request.url.clone(), as_attr, request.crossorigin.as_deref(), false);
            }
            return self.fetch_document_resource(page, loader, request, finish);
        };
        let slot = Rc::new(RefCell::new(PreloadSlot {
            epoch: self.sw_epoch(page),
            integrity: request.integrity.clone(),
            cors: request.kind == ResourceKind::ModuleScript || request.crossorigin.is_some(),
            ..PreloadSlot::default()
        }));
        {
            let Some(mut doc) = self.doc_mut(page) else { return None };
            // A link of the same shape already preloads (or holds) it: this one waits for that
            // fetch's outcome (or takes a copy of what it holds) instead of fetching again.
            if let Some(first) = doc
                .preloads
                .fetched
                .iter()
                .find(|(k, v)| {
                    let b = v.borrow();
                    !b.early_hints
                        && k.matches_preload(&shape)
                        && preload_duplicate_integrity_matches(b.integrity.as_deref(), request.integrity.as_deref())
                })
                .map(|(_, s)| s.clone())
                .or_else(|| {
                    doc.preloads
                        .find_early_hints(&shape, request.integrity.as_deref())
                        .map(|(_, s)| s)
                })
            {
                let held = first.borrow().result.clone();
                match held {
                    Some(res) => {
                        drop(doc);
                        self.scheduler().post(TaskSource::Networking, move |b| finish(b, res));
                    }
                    None => first.borrow_mut().followers.push(finish),
                }
                return None;
            }
            if let Some(as_attr) = preload_as {
                let spec_id = doc.nav.record_preload(request.url.clone(), as_attr, request.crossorigin.as_deref(), false);
                slot.borrow_mut().speculation_id = Some(spec_id);
            }
            if doc.preloads.fetched.len() >= MAX_PRELOADS {
                drop(doc);
                return self.fetch_document_resource_with(page, loader, request, finish, false);
            }
            doc.preloads.add_fetched(shape.clone(), slot.clone());
            if matches!(request.kind, crate::ResourceKind::Fetch | crate::ResourceKind::Font) {
                if let Some(dom) = doc.main_frame.page_dom.as_ref() {
                    dom.note_claimable_preload();
                }
            }
        }
        let weak = Rc::downgrade(&slot);
        // This fetch must not take its own entry (or another preload's): `consume` off.
        self.fetch_document_resource_with(
            page,
            loader,
            request,
            Box::new(move |b, result| {
                b.preload_fetched(page, weak, &result);
                finish(b, result)
            }),
            false,
        )
    }

    /// Whether a CSP policy of the document governs `request`'s destination, or a
    /// `Connection-Allowlist` applies. Such a request is checked by the loader (with its element's
    /// nonce and its own violation reports) before it fetches; a request that took a preload's
    /// response would skip that check, and a preload's response was checked as the link's request,
    /// so nothing is kept or taken then (the same rule as the speculative fetches').
    fn preload_governed(&self, page: FrameKey, request: &FetchRequest) -> bool {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return true };
        let Some(list) = pyro_webapi::csp::policy_list(&bindings) else { return false };
        // A policy that upgrades or blocks by scheme changes the request itself (a `<meta>` after
        // the preload can add one): the loader applies it, so the preload's response is not used.
        if list.has_allowlist() || pyro_webapi::csp::rewrites_requests(&bindings) {
            return true;
        }
        request.kind == ResourceKind::Script
            && list.policies.iter().any(|p| p.directive("script-src-elem").is_some() || p.directive("script-src").is_some())
    }

    /// A preload fetch completed: the request that took it gets the response, else it is kept
    /// (including SRI/network errors so consumers fail without a duplicate fetch) for the first
    /// request that comes.
    fn preload_fetched(
        &mut self,
        page: FrameKey,
        slot: std::rc::Weak<RefCell<PreloadSlot>>,
        result: &Result<crate::Resource, String>,
    ) {
        let Some(slot) = slot.upgrade() else { return };
        let (waiter, followers) = {
            let mut s = slot.borrow_mut();
            (s.waiter.take(), std::mem::take(&mut s.followers))
        };
        let (consumed, integrity, cors) = {
            let s = slot.borrow();
            (s.consumed, s.integrity.clone(), s.cors)
        };
        let origin = self.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_default();
        let mut outcome = Some(match result {
            Ok(r) => match crate::loader::integrity_error(r, integrity.as_deref(), cors, &origin) {
                Some(e) => Err(e),
                None => Ok(r.clone()),
            },
            Err(e) => Err(e.clone()),
        });
        if let Some(mut doc) = self.doc_mut(page) {
            // Dropped meanwhile (the controller changed): not in the table, nothing to keep.
            let listed = doc.preloads.fetched.iter().any(|(_, s)| Rc::ptr_eq(s, &slot));
            let held = doc.preloads.fetched_bytes;
            let keep_ok = matches!(&outcome, Some(Ok(r)) if listed && !consumed && held + r.body.len() <= MAX_PRELOADED_BYTES);
            let keep_err = matches!(&outcome, Some(Err(e)) if listed && !consumed && !e.starts_with(pyro_net::csp::BLOCKED_BY_CSP));
            if keep_ok {
                if let Some(Ok(r)) = &outcome {
                    doc.preloads.fetched_bytes += r.body.len();
                }
                let stored = if waiter.is_some() { outcome.clone() } else { outcome.take() };
                slot.borrow_mut().result = stored;
            } else if keep_err {
                let stored = if waiter.is_some() { outcome.clone() } else { outcome.take() };
                slot.borrow_mut().result = stored;
            } else if listed {
                doc.preloads.remove_fetched_slot(&slot);
            }
        }
        if let Some(waiter) = waiter {
            if let Some(outcome) = outcome {
                waiter(self, outcome);
            }
        }
        for follower in followers {
            follower(self, result.clone());
        }
    }

    /// The service worker controller epoch of `page`'s document ([`pyro_webapi::PageDom::service_worker_epoch`]).
    fn sw_epoch(&self, page: FrameKey) -> u32 {
        self.doc(page).and_then(|d| d.main_frame.page_dom.as_ref().map(|b| b.service_worker_epoch())).unwrap_or(0)
    }

    /// A request of `page`'s document that a preload of the same shape answers: `Ok` with the
    /// request's cancellation handle when the preload's response is (or will be) its own, else
    /// the request's completion back. Free when the document has no preload to take.
    pub(crate) fn claim_preload(
        &mut self,
        page: FrameKey,
        request: &FetchRequest,
        done: crate::loader::FetchDone,
    ) -> Result<Option<crate::loader::ResourceCancellation>, crate::loader::FetchDone> {
        if self.doc(page).is_none_or(|d| !d.preloads.fetched_urls.contains_key(&request.url)) {
            return Err(done);
        }
        let Some(shape) = crate::speculate::Shape::of(self, request) else { return Err(done) };
        let governed = self.preload_governed(page, request);
        let (_, slot) = {
            let Some(doc) = self.doc(page) else { return Err(done) };
            let exact = (!governed)
                .then(|| doc.preloads.find_preload(&shape, request.integrity.as_deref()))
                .flatten();
            let found = exact.or_else(|| doc.preloads.find_early_hints(&shape, request.integrity.as_deref()));
            let Some(found) = found else { return Err(done) };
            found
        };
        // If this is an Early Hints preload and the final document has CSP, check whether the
        // document's CSP actually blocks the request: if allowed, consume the Early Hints preload;
        // if blocked, fall through to the normal loader so CSP blocks and reports the violation.
        if slot.borrow().early_hints && self.early_hints_csp_blocks(page, request) {
            return Err(done);
        }
        let own_guard = if request.csp.is_none() {
            if let (Some(dest), Some(bindings), Ok(url)) = (
                crate::loader::csp_dest(request),
                self.doc(page).and_then(|p| p.main_frame.page_dom.clone()),
                url::Url::parse(&request.url),
            ) {
                let check = crate::loader::csp_request_for(request, url, dest);
                match pyro_webapi::csp::check_request(&bindings, check, None) {
                    Ok(guard) => guard.map(|g| (bindings, g)),
                    Err(_) => {
                        let error = format!("{} {}", pyro_net::csp::BLOCKED_BY_CSP, request.url);
                        self.scheduler().post(TaskSource::Networking, move |b| done(b, Err(error)));
                        return Ok(None);
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let done: crate::loader::FetchDone = if let Some((bindings, guard)) = own_guard {
            Box::new(move |b: &mut Browser, mut result: Result<crate::Resource, String>| {
                if let Ok(ref resource) = result {
                    if let Ok(resp_url) = url::Url::parse(&resource.url) {
                        if !guard.allows_response(&resp_url) {
                            result = Err(format!("{} {}", pyro_net::csp::BLOCKED_BY_CSP, resource.url));
                        }
                    }
                }
                pyro_webapi::csp::report_guard(&bindings, Some(&guard), None);
                done(b, result)
            })
        } else if let Some(guard) = request.csp.clone() {
            Box::new(move |b: &mut Browser, mut result: Result<crate::Resource, String>| {
                if let Ok(ref resource) = result {
                    if let Ok(resp_url) = url::Url::parse(&resource.url) {
                        if !guard.allows_response(&resp_url) {
                            result = Err(format!("{} {}", pyro_net::csp::BLOCKED_BY_CSP, resource.url));
                        }
                    }
                }
                done(b, result)
            })
        } else {
            done
        };
        let Some(mut doc) = self.doc_mut(page) else { return Err(done) };
        if slot.borrow().consumed {
            return Err(done);
        }
        // Another service worker controller since the fetch: its response is not this request's.
        let epoch = doc.main_frame.page_dom.as_ref().map(|b| b.service_worker_epoch()).unwrap_or(0);
        if slot.borrow().epoch != epoch {
            let held = slot.borrow_mut().result.take().and_then(Result::ok).map_or(0, |r| r.body.len());
            doc.preloads.fetched_bytes = doc.preloads.fetched_bytes.saturating_sub(held);
            doc.preloads.remove_fetched_slot(&slot);
            return Err(done);
        }
        let spec_id = slot.borrow().speculation_id;
        if let Some(id) = spec_id {
            doc.nav.mark_preload_used(id);
        }
        let kept = slot.borrow_mut().result.take();
        match kept {
            // Complete: delivered as a task, and gone from the table.
            Some(outcome) => {
                doc.preloads.remove_fetched_slot(&slot);
                if let Ok(ref resource) = outcome {
                    doc.preloads.fetched_bytes = doc.preloads.fetched_bytes.saturating_sub(resource.body.len());
                }
                drop(doc);
                self.scheduler().post(TaskSource::Networking, move |b| done(b, outcome));
                Ok(None)
            }
            // In flight: the response comes to `done` when the preload completes.
            None => {
                {
                    let mut s = slot.borrow_mut();
                    s.consumed = true;
                    s.waiter = Some(done);
                }
                drop(doc);
                let weak = Rc::downgrade(&slot);
                // The request went away (its element was removed): the response is dropped.
                Ok(Some(crate::loader::ResourceCancellation::new(move || {
                    if let Some(slot) = weak.upgrade() {
                        slot.borrow_mut().waiter = None;
                    }
                })))
            }
        }
    }

    /// Whether the committed document's CSP blocks `request` (used when checking if an Early Hints
    /// preload may be consumed by the committed document).
    fn early_hints_csp_blocks(&self, page: FrameKey, request: &FetchRequest) -> bool {
        let Some(bindings) = self.doc(page).and_then(|p| p.main_frame.page_dom.clone()) else { return true };
        let Some(list) = pyro_webapi::csp::policy_list(&bindings) else { return false };
        if list.has_allowlist() || pyro_webapi::csp::rewrites_requests(&bindings) {
            return true;
        }
        let Some(dest) = crate::loader::csp_dest(request) else { return false };
        let Ok(url) = url::Url::parse(&request.url) else { return true };
        let check = pyro_net::csp::CspRequest::new(url, dest);
        list.pre_request(&check).blocked
    }

    /// Discards any pending Early Hints preloads for `(page_id, frame_id, loader_id)` (e.g. on a
    /// cross-origin redirect before the final response).
    pub(crate) fn discard_early_hints(&mut self, page_id: crate::PageId, frame_id: &str, loader_id: &str) {
        let Some(frame_key) = self.page(page_id).and_then(|p| p.frames.key_of(frame_id)) else { return };
        self.early_hints.remove(&(frame_key, loader_id.to_owned()));
    }

    /// Processes an HTTP 103 Early Hints response for an in-flight document navigation: starts
    /// preloads and modulepreloads immediately (enforcing any CSP and Referrer-Policy in the 103
    /// response) and holds them in `self.early_hints` until `adopt_early_hints` at commit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_early_hints(
        &mut self,
        page_id: crate::PageId,
        frame_id: String,
        loader_id: String,
        eh_url: url::Url,
        links: Vec<LinkFetch>,
        csp_headers: Vec<String>,
        referrer_policy: Option<pyro_net::ReferrerPolicy>,
        eh_allowlist: Option<std::sync::Arc<pyro_net::connection_allowlist::ConnectionPolicy>>,
        eh_coep: pyro_net::EmbedderPolicy,
    ) {
        let Some(frame_key) = self.page(page_id).and_then(|p| p.frames.key_of(&frame_id)) else { return };
        if frame_key.child.is_some() {
            return;
        }
        if !self.doc(frame_key).is_some_and(|d| d.pending_loader.as_ref().is_some_and(|l| l.0 == loader_id)) {
            return;
        }
        let Some(resource_loader) = self.loader_for(frame_key) else { return };
        let eh_csp = if csp_headers.is_empty() && eh_allowlist.is_none() {
            None
        } else {
            let mut policies = Vec::new();
            for h in &csp_headers {
                for part in h.split(',') {
                    let part = part.trim();
                    if !part.is_empty() {
                        policies.push(pyro_net::csp::Policy::parse(
                            part,
                            pyro_net::csp::PolicySource::Header,
                            pyro_net::csp::Disposition::Enforce,
                        ));
                    }
                }
            }
            Some(std::sync::Arc::new(pyro_net::csp::PolicyList {
                policies,
                self_origin: pyro_net::csp::SelfOrigin::parse(&eh_url.origin().ascii_serialization()),
                allowlist: eh_allowlist,
            }))
        };
        let bundle = Rc::new(RefCell::new(EarlyHintsBundle {
            coep: eh_coep,
            ..EarlyHintsBundle::default()
        }));
        self.early_hints.insert((frame_key, loader_id.clone()), bundle.clone());
        let policy = referrer_policy.unwrap_or(pyro_net::ReferrerPolicy::StrictOriginWhenCrossOrigin);
        let origin_str = eh_url.origin().ascii_serialization();
        for link in links.into_iter().take(MAX_PRELOADS) {
            if link.is_preconnect {
                if let Some(url) = link.href.as_deref().and_then(|t| eh_url.join(t.trim()).ok()).map(|u| u.to_string()) {
                    bundle.borrow_mut().speculation_preconnects.push((url, link.crossorigin));
                }
                continue;
            }
            if link.kind == ResourceKind::Prefetch {
                continue;
            }
            let Some(url) = link
                .href
                .as_deref()
                .and_then(|t| eh_url.join(t.trim()).ok())
                .map(|u| u.to_string())
            else {
                continue;
            };
            let mut request = FetchRequest {
                purpose: None,
                csp: None,
                required_csp: None,
                required_connection_allowlist: None,
                initiator_origin: Some(origin_str.clone()),
                parser_priority: false,
                render_blocking: false,
                credentials: None,
                post: None,
                url: url.clone(),
                kind: link.kind,
                page: frame_key.page,
                referrer: Some(eh_url.to_string()),
                referrer_policy: Some(policy),
                frame_id: Some(frame_id.clone()),
                loader_id: Some(loader_id.clone()),
                crossorigin: link.crossorigin.clone(),
                initiator: Some(pyro_webapi::resource_timing::Initiator::EarlyHints),
                module: None,
                part: None,
                accept_signature: None,
            ch_width: None,
                integrity: link.integrity.clone(),
                initiator_url: None,
            };
            if let Some(list) = &eh_csp {
                if let (Some(dest), Ok(parsed)) = (crate::loader::csp_dest(&request), url::Url::parse(&url)) {
                    let check = pyro_net::csp::CspRequest::new(parsed, dest);
                    if list.pre_request(&check).blocked {
                        continue;
                    }
                    request.csp = Some(pyro_net::csp::RequestCsp::new(list.clone(), check));
                }
            }
            if link.kind == ResourceKind::Preconnect {
                resource_loader.preconnect(self, request);
                continue;
            }
            if link.kind == ResourceKind::ModuleScript {
                let mod_ty = link.module.unwrap_or(pyro_js::ModuleType::JavaScript);
                let mod_key = (url.clone(), mod_ty);
                {
                    let mut b = bundle.borrow_mut();
                    if b.preloads.modules.contains_key(&mod_key) {
                        continue;
                    }
                    b.preloads.modules.insert(mod_key.clone(), ModuleEntry::Pending(Vec::new()));
                }
                let bundle_cb = bundle.clone();
                let finish_key = mod_key;
                let integrity = link.integrity.clone();
                let lid = loader_id.clone();
                let done: crate::loader::FetchDone = Box::new(move |b: &mut Browser, mut result| {
                    if let Ok(r) = &mut result {
                        if let Some(report) = r.timing.take() {
                            let committed = bundle_cb.borrow().committed_dom.clone();
                            if let Some(dom) = committed {
                                dom.queue_resource_timing(*report);
                            } else {
                                bundle_cb.borrow_mut().timing_reports.push(*report);
                            }
                        }
                    }
                    let outcome = preload_outcome(
                        b,
                        frame_key,
                        result,
                        integrity.as_deref(),
                        true,
                        Some(mod_ty),
                        ResourceKind::ModuleScript,
                    );
                    if bundle_cb.borrow().committed_dom.is_some() {
                        if b.doc(frame_key).is_some_and(|d| d.main_frame.loader_id.0 == lid) {
                            b.module_preloaded(frame_key, &finish_key, outcome);
                        }
                    } else {
                        let mut bd = bundle_cb.borrow_mut();
                        match outcome {
                            Ok(source) => {
                                bd.preloads.modules.insert(finish_key, ModuleEntry::Done(source));
                            }
                            Err(_) => {
                                bd.preloads.modules.remove(&finish_key);
                            }
                        }
                    }
                });
                resource_loader.fetch(self, request, done);
            } else {
                let Some(shape) = crate::speculate::Shape::of(self, &request) else { continue };
                let slot = Rc::new(RefCell::new(PreloadSlot {
                    early_hints: true,
                    integrity: request.integrity.clone(),
                    cors: request.crossorigin.is_some(),
                    ..PreloadSlot::default()
                }));
                {
                    let mut bd = bundle.borrow_mut();
                    if bd.preloads.fetched.iter().any(|(k, _)| k.matches_early_hints(&shape))
                        || bd.preloads.fetched.len() >= MAX_PRELOADS
                    {
                        continue;
                    }
                    if let Some(as_attr) = link.preload_as.clone() {
                        bd.next_speculation_id += 1;
                        let eh_id = bd.next_speculation_id;
                        slot.borrow_mut().speculation_id = Some(eh_id);
                        bd.speculation_preloads.push((eh_id, url.clone(), as_attr, link.crossorigin.clone()));
                    }
                    bd.preloads.add_fetched(shape.clone(), slot.clone());
                }
                let weak = Rc::downgrade(&slot);
                let bundle_cb = bundle.clone();
                let done: crate::loader::FetchDone = Box::new(move |b: &mut Browser, mut result| {
                    if let Ok(r) = &mut result {
                        if let Some(report) = r.timing.take() {
                            let committed = bundle_cb.borrow().committed_dom.clone();
                            if let Some(dom) = committed {
                                dom.queue_resource_timing(*report);
                            } else {
                                bundle_cb.borrow_mut().timing_reports.push(*report);
                            }
                        }
                    }
                    if bundle_cb.borrow().committed_dom.is_some() {
                        b.preload_fetched(frame_key, weak, &result);
                    } else if let Some(slot) = weak.upgrade() {
                        let mut bd = bundle_cb.borrow_mut();
                        let listed = bd.preloads.fetched.iter().any(|(_, s)| Rc::ptr_eq(s, &slot));
                        match result {
                            Ok(r) if listed && bd.preloads.fetched_bytes + r.body.len() <= MAX_PRELOADED_BYTES => {
                                bd.preloads.fetched_bytes += r.body.len();
                                slot.borrow_mut().result = Some(Ok(r));
                            }
                            _ if listed => bd.preloads.remove_fetched_slot(&slot),
                            _ => {}
                        }
                    }
                });
                resource_loader.fetch(self, request, done);
            }
        }
    }

    /// Transfers any pending Early Hints preloads and ResourceTiming entries for `(page, loader_id)`
    /// into the newly committed document.
    pub(crate) fn adopt_early_hints(&mut self, page: FrameKey, loader_id: &str, page_dom: &Rc<pyro_webapi::PageDom>) {
        let Some(bundle) = self.early_hints.remove(&(page, loader_id.to_owned())) else { return };
        if bundle.borrow().coep != page_dom.embedder_policy() {
            return;
        }
        let epoch = page_dom.service_worker_epoch();
        let (fetched, fetched_bytes, modules, reports, spec_preconnects, spec_preloads) = {
            let mut bd = bundle.borrow_mut();
            bd.committed_dom = Some(page_dom.clone());
            let fetched = std::mem::take(&mut bd.preloads.fetched);
            let fetched_bytes = std::mem::replace(&mut bd.preloads.fetched_bytes, 0);
            bd.preloads.fetched_urls.clear();
            let modules = std::mem::take(&mut bd.preloads.modules);
            let reports = std::mem::take(&mut bd.timing_reports);
            let spec_preconnects = std::mem::take(&mut bd.speculation_preconnects);
            let spec_preloads = std::mem::take(&mut bd.speculation_preloads);
            (fetched, fetched_bytes, modules, reports, spec_preconnects, spec_preloads)
        };
        let claimable = !fetched.is_empty();
        if let Some(mut doc) = self.doc_mut(page) {
            for (url, crossorigin) in spec_preconnects {
                doc.nav.record_preconnect(&url, crossorigin.as_deref(), true);
            }
            let mut id_map = std::collections::HashMap::new();
            for (eh_id, url, as_attr, crossorigin) in spec_preloads {
                let real_id = doc.nav.record_preload(url, as_attr, crossorigin.as_deref(), true);
                id_map.insert(eh_id, real_id);
            }
            for (shape, slot) in fetched {
                {
                    let mut s = slot.borrow_mut();
                    s.epoch = epoch;
                    if let Some(eh_id) = s.speculation_id {
                        s.speculation_id = id_map.get(&eh_id).copied();
                    }
                }
                doc.preloads.add_fetched(shape, slot);
            }
            doc.preloads.fetched_bytes += fetched_bytes;
            for (url, entry) in modules {
                doc.preloads.modules.entry(url).or_insert(entry);
            }
        }
        if claimable {
            page_dom.note_claimable_preload();
        }
        for report in reports {
            page_dom.queue_resource_timing(report);
        }
    }
}

/// What a `<link rel=prefetch>`'s fetch needs from the link.
struct PrefetchTarget {
    node: NodeId,
    hold: Rc<crate::loader::ResourceNode>,
    bindings: Rc<pyro_webapi::PageDom>,
    crossorigin: Option<String>,
    referrer_policy: Option<pyro_net::ReferrerPolicy>,
    referrer: Option<String>,
    prefetch_dest: Option<pyro_net::Destination>,
}

/// A compression dictionary's request (`ResourceKind::Dictionary`).
fn dictionary_request(
    page: FrameKey,
    url: String,
    frame_id: String,
    loader_id: String,
    referrer: Option<String>,
    referrer_policy: Option<pyro_net::ReferrerPolicy>,
    crossorigin: Option<String>,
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
        kind: ResourceKind::Dictionary,
        page: page.page,
        referrer,
        referrer_policy,
        frame_id: Some(frame_id),
        loader_id: Some(loader_id),
        crossorigin,
        initiator: Some(pyro_webapi::resource_timing::Initiator::Link),
        module: None,
        part: None,
        accept_signature: None,
            ch_width: None,
        integrity: None,
        initiator_url: None,
    }
}

/// The URL (as written) an `imagesrcset` with `imagesizes` selects for `viewport`, HTML's "select an
/// image source".
fn image_source(srcset: &str, sizes: Option<&str>, viewport: &pyro_dom::media::Viewport, href: Option<&str>) -> Option<String> {
    let mut candidates = pyro_dom::picture::parse_srcset_with_sizes(srcset, sizes, viewport);
    // As an `<img>`'s `src`: the link's `href` is the 1x candidate of a set with neither a 1x
    // candidate nor width descriptors.
    if let Some(href) = href.map(str::trim).filter(|h| !h.is_empty()) {
        if !pyro_dom::picture::srcset_has_width_descriptor(srcset) && !candidates.iter().any(|c| c.density == 1.0) {
            candidates.push(pyro_dom::picture::Candidate { url: href.to_owned(), density: 1.0 });
        }
    }
    pyro_dom::picture::pick_candidate(&candidates, viewport.device_scale_factor).map(|c| c.url.clone())
}

/// What a preload's response gives its waiter: SRI (a mismatching or opaque response is a network
/// error, reported to the console), a modulepreload's strict MIME check and UTF-8 decoding, else the
/// text.
fn preload_outcome(
    b: &mut Browser,
    page: FrameKey,
    result: Result<crate::Resource, String>,
    integrity: Option<&str>,
    cors: bool,
    module: Option<pyro_js::ModuleType>,
    kind: ResourceKind,
) -> Result<String, String> {
    match result {
        Ok(r) if module.is_some() => {
            if !(200..300).contains(&r.status) {
                return Err(format!("HTTP {} for {}", r.status, r.url));
            }
            let origin = b.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_default();
            if let Some(e) = crate::loader::integrity_error(&r, integrity, cors, &origin) {
                b.report_console_error(page, &e);
                return Err(e);
            }
            pyro_webapi::module_script::decode_module_source(module.unwrap(), &r.mime, &r.body, &r.url)
        }
        Ok(r) => {
            if kind == ResourceKind::Script && pyro_net::script_response_blocked(&r.mime, r.nosniff) {
                return Err(format!(
                    "Refused to execute preloaded script from '{}': MIME type ('{}') is not executable",
                    r.url, r.mime
                ));
            }
            if kind == ResourceKind::Stylesheet && r.nosniff && !r.mime.trim().eq_ignore_ascii_case("text/css") {
                return Err(format!(
                    "Refused to apply preloaded style from '{}': MIME type ('{}') is not text/css",
                    r.url, r.mime
                ));
            }
            if kind == ResourceKind::Track && r.nosniff && !r.mime.trim().eq_ignore_ascii_case("text/vtt") {
                return Err(format!(
                    "Refused to load preloaded track from '{}': MIME type ('{}') is not text/vtt",
                    r.url, r.mime
                ));
            }
            let origin = b.doc(page).map(|p| p.main_frame.origin.clone()).unwrap_or_default();
            match crate::loader::integrity_error(&r, integrity, cors, &origin) {
                Some(e) => {
                    b.report_console_error(page, &e);
                    Err(e)
                }
                None => Ok(r.text()),
            }
        }
        Err(e) => Err(e),
    }
}

impl Browser {
    /// `<link rel=compression-dictionary>`: fetches the dictionary at `url` (the network client
    /// registers it), a fetch of its own each time the link's URL or CORS settings change (no
    /// fetch is shared between links) once the document has loaded, and the link gets `load` for
    /// any response or `error` for a network error, as a prefetch.
    fn dictionary_link(&mut self, page: FrameKey, frame: &crate::Frame, url: String, target: PrefetchTarget) {
        let PrefetchTarget { node, hold, bindings, crossorigin, referrer_policy, referrer, prefetch_dest: _ } = target;
        let doc_id = bindings.document();
        let loader = frame.loader_id.clone();
        let (frame_id, loader_id) = (frame.id.0.clone(), frame.loader_id.0.clone());
        self.after_load(page, &loader, move |b: &mut Browser| {
            if bindings.is_disposed() || bindings.document() != doc_id {
                return;
            }
            let finish = move |_: &mut Browser, result: Result<crate::Resource, String>| {
                let _hold = hold;
                if bindings.is_disposed() || bindings.document() != doc_id {
                    return;
                }
                pyro_webapi::lifecycle::resource_loaded(&bindings, node, result.is_ok());
            };
            let Some(resource_loader) = b.loader_for(page) else {
                b.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
                return;
            };
            let mut request = dictionary_request(page, url, frame_id, loader_id, referrer, referrer_policy, crossorigin);
            let Some(finish) = b.element_csp_check(page, &mut request, node, Box::new(finish)) else { return };
            if let Some(cancel) = b.fetch_document_resource(page, &resource_loader, request, finish) {
                cancel.disarm();
            }
        });
    }

    /// The document's `Link` headers with `rel=preload`, `modulepreload` or `prefetch`
    /// ([`link_header_fetches`]): each is fetched at once, as its `<link>` would be (its `media`
    /// against the document's viewport, `imagesrcset` choosing an image, `integrity` and
    /// `crossorigin` as on the element), under the document's CSP and `Connection-Allowlist`
    /// (checked by the loader as it is for any request the document makes that no element
    /// checked). They share the document's preload state with the elements: a header modulepreload
    /// is the module-map entry a later `<link rel=modulepreload>` or `import()` takes, a header
    /// prefetch the one a `<link rel=prefetch>` joins. A header preload (as a `<link>`'s) fills
    /// the HTTP cache the later element's request reads.
    pub(crate) fn link_headers(&mut self, page: FrameKey, links: Vec<LinkFetch>) {
        let Some(frame) = self.doc(page).map(|d| d.main_frame.clone()) else { return };
        let Some(bindings) = frame.page_dom.clone() else { return };
        let Some(resource_loader) = self.loader_for(page) else { return };
        let viewport = bindings.viewport();
        for link in links.into_iter().take(MAX_PRELOADS) {
            // `media`: a link whose query does not match the viewport is not fetched.
            if link.media.as_deref().is_some_and(|m| !m.trim().is_empty() && !pyro_dom::media::matches(m, &viewport)) {
                continue;
            }
            let target = link
                .srcset
                .as_deref()
                .and_then(|srcset| image_source(srcset, link.sizes.as_deref(), &viewport, link.href.as_deref()))
                .or_else(|| link.href.clone());
            let Some(url) = target
                .and_then(|t| url::Url::parse(&link.base).ok()?.join(t.trim()).ok())
                .map(|u| u.to_string())
            else {
                continue;
            };
            if link.is_preconnect {
                if let Some(doc) = self.doc(page) {
                    doc.nav.record_preconnect(&url, link.crossorigin.as_deref(), false);
                }
                continue;
            }
            match link.kind {
                ResourceKind::Preconnect => {
                    let request = FetchRequest {
                        purpose: None,
                        csp: None,
                        required_csp: None,
                        required_connection_allowlist: None,
                        initiator_origin: None,
                        parser_priority: false,
                        render_blocking: false,
                        credentials: None,
                        post: None,
                        url,
                        kind: ResourceKind::Preconnect,
                        page: page.page,
                        referrer: None,
                        referrer_policy: link.referrer_policy,
                        frame_id: Some(frame.id.0.clone()),
                        loader_id: Some(frame.loader_id.0.clone()),
                        crossorigin: link.crossorigin,
                        initiator: None,
                        module: None,
                        part: None,
                        accept_signature: None,
                        ch_width: None,
                        integrity: None,
                        initiator_url: None,
                    };
                    resource_loader.preconnect(self, request);
                }
                ResourceKind::Prefetch => self.prefetch_header(page, &frame, url, link.crossorigin),
                ResourceKind::ModuleScript => {
                    // Integrity Policy: the header preload is a script request with the link's metadata.
                    let module = link.module.unwrap_or(pyro_js::ModuleType::JavaScript);
                    if module == pyro_js::ModuleType::JavaScript
                        && pyro_webapi::integrity_policy::blocks_script(&bindings, &url, link.integrity.as_deref().unwrap_or_default(), true)
                    {
                        continue;
                    }
                    let Some(finish) = self.module_header(page, &frame, &url, link.integrity.clone(), module) else { continue };
                    self.fetch_header(
                        page,
                        &frame,
                        &resource_loader,
                        url,
                        ResourceKind::ModuleScript,
                        link.crossorigin,
                        link.nonce,
                        link.referrer_policy,
                        link.integrity,
                        link.module,
                        None,
                        finish,
                    );
                }
                kind => {
                    let cors = link.crossorigin.is_some();
                    let integrity = link.integrity.clone();
                    let delay_load = matches!(kind, ResourceKind::Stylesheet | ResourceKind::Icon);
                    if delay_load {
                        if let Some(mut doc) = self.doc_mut(page) {
                            doc.preloads.pending_headers += 1;
                        }
                    }
                    let loader = frame.loader_id.clone();
                    let finish = move |b: &mut Browser, result: Result<crate::Resource, String>| {
                        // A failed integrity check is reported to the console, as the element's.
                        let _ = preload_outcome(b, page, result, integrity.as_deref(), cors, None, kind);
                        if delay_load {
                            if let Some(mut doc) = b.doc_mut(page).filter(|d| d.main_frame.loader_id == loader) {
                                doc.preloads.pending_headers = doc.preloads.pending_headers.saturating_sub(1);
                            }
                            b.fire_load_if_ready(page);
                        }
                    };
                    self.fetch_header(
                        page,
                        &frame,
                        &resource_loader,
                        url,
                        kind,
                        link.crossorigin,
                        link.nonce,
                        link.referrer_policy,
                        link.integrity,
                        None,
                        link.preload_as,
                        Box::new(finish),
                    );
                }
            }
        }
    }

    pub(crate) fn subresource_link_headers(
        &mut self,
        page_id: crate::PageId,
        frame_id: Option<&str>,
        loader_id: Option<&str>,
        links: Vec<LinkFetch>,
    ) {
        let Some(frame_id) = frame_id else { return };
        let Some(frame_key) = self.page(page_id).and_then(|p| p.frames.key_of(frame_id)) else { return };
        if self.doc(frame_key).is_some_and(|d| Some(d.main_frame.loader_id.0.as_str()) == loader_id) {
            self.link_headers(frame_key, links);
        }
    }

    /// Starts a header link's request (the document's loader checks the CSP and allowlist).
    #[allow(clippy::too_many_arguments)]
    fn fetch_header(
        &mut self,
        page: FrameKey,
        frame: &crate::Frame,
        resource_loader: &Rc<dyn crate::loader::ResourceLoader>,
        url: String,
        kind: ResourceKind,
        crossorigin: Option<String>,
        nonce: Option<String>,
        referrer_policy: Option<pyro_net::ReferrerPolicy>,
        integrity: Option<String>,
        module: Option<pyro_js::ModuleType>,
        preload_as: Option<String>,
        finish: crate::loader::FetchDone,
    ) {
        let mut request = FetchRequest {
            purpose: None,
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url,
            kind,
            page: page.page,
            referrer: frame.navigation_referrer(),
            referrer_policy,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin,
            initiator: Some(pyro_webapi::resource_timing::Initiator::Link),
            module,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity,
            initiator_url: None,
        };
        let finish = if let Some(nonce) = nonce.filter(|n| !n.is_empty()) {
            let Some(finish) = self.nonce_csp_check(page, &mut request, &nonce, finish) else { return };
            finish
        } else {
            finish
        };
        if let Some(cancel) = self.fetch_preload(page, resource_loader, request, preload_as, finish) {
            cancel.disarm();
        }
    }

    /// A header modulepreload of `url`: the module-map entry (`Pending`) a link or an import of the
    /// URL waits on, and the callback that fills it. `None` when the document already fetched (or
    /// is fetching) the URL.
    fn module_header(
        &mut self,
        page: FrameKey,
        frame: &crate::Frame,
        url: &str,
        integrity: Option<String>,
        module: pyro_js::ModuleType,
    ) -> Option<crate::loader::FetchDone> {
        let key = (url.to_owned(), module);
        {
            let mut doc = self.doc_mut(page)?;
            if doc.preloads.modules.contains_key(&key) {
                return None;
            }
            doc.preloads.modules.insert(key.clone(), ModuleEntry::Pending(Vec::new()));
        }
        let loader = frame.loader_id.clone();
        let finish_key = key;
        Some(Box::new(move |b: &mut Browser, result: Result<crate::Resource, String>| {
            // A module preload is a CORS request: SRI needs no opaque response check beyond it.
            let result = preload_outcome(b, page, result, integrity.as_deref(), true, Some(module), ResourceKind::ModuleScript);
            if b.doc(page).is_none_or(|d| d.main_frame.loader_id != loader) {
                return;
            }
            b.module_preloaded(page, &finish_key, result);
        }))
    }

    /// A header prefetch of `url`: the document's prefetch entry for the URL (a `<link rel=prefetch>`
    /// of it joins that fetch's outcome), one fetch per URL.
    fn prefetch_header(&mut self, page: FrameKey, frame: &crate::Frame, url: String, crossorigin: Option<String>) {
        {
            let Some(mut doc) = self.doc_mut(page) else { return };
            let prefetches = &mut doc.preloads.prefetches;
            if prefetches.contains_key(&url) || prefetches.len() >= MAX_PRELOADS {
                return;
            }
            prefetches.insert(url.clone(), PrefetchEntry::Pending(Vec::new()));
        }
        // Mixed content, as `prefetch_link`'s: a secure document does not prefetch an insecure URL.
        let blocked = frame.origin.starts_with("https:")
            && pyro_net::Url::parse(&url).is_ok_and(|u| !pyro_net::secure_context::is_potentially_trustworthy_url(&u));
        let (loader, finish_url) = (frame.loader_id.clone(), url.clone());
        let finish = move |b: &mut Browser, result: Result<crate::Resource, String>| {
            let ok = result.is_ok();
            let waiters = match b.doc_mut(page) {
                Some(mut doc) if doc.main_frame.loader_id == loader => match doc.preloads.prefetches.remove(&finish_url) {
                    Some(PrefetchEntry::Pending(waiters)) => {
                        if ok {
                            doc.preloads.prefetches.insert(finish_url.clone(), PrefetchEntry::Done);
                        }
                        waiters
                    }
                    Some(PrefetchEntry::Done) => {
                        doc.preloads.prefetches.insert(finish_url.clone(), PrefetchEntry::Done);
                        Vec::new()
                    }
                    None => Vec::new(),
                },
                _ => Vec::new(),
            };
            for waiter in waiters {
                waiter(b, ok);
            }
        };
        if blocked {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("net::ERR_BLOCKED_BY_CLIENT".into())));
            return;
        }
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
            return;
        };
        self.fetch_header(
            page,
            frame,
            &resource_loader,
            url,
            ResourceKind::Prefetch,
            crossorigin,
            None,
            None,
            None,
            None,
            None,
            Box::new(finish),
        );
    }

    /// The document's `Link` headers with `rel=compression-dictionary`: each is fetched once the
    /// document has loaded (CSP checks it at the document, `connect-src`).
    pub(crate) fn dictionary_headers(&mut self, page: FrameKey, urls: Vec<String>) {
        let Some(frame) = self.doc(page).map(|d| d.main_frame.clone()) else { return };
        let loader = frame.loader_id.clone();
        for url in urls.into_iter().take(MAX_PRELOADS) {
            let (frame_id, loader_id) = (frame.id.0.clone(), frame.loader_id.0.clone());
            let referrer = frame.navigation_referrer();
            self.after_load(page, &loader, move |b: &mut Browser| {
                let Some(resource_loader) = b.loader_for(page) else { return };
                let request = dictionary_request(page, url, frame_id, loader_id, referrer, None, None);
                if let Some(cancel) = b.fetch_document_resource(page, &resource_loader, request, Box::new(|_, _| {})) {
                    cancel.disarm();
                }
            });
        }
    }

    /// Runs `fetch` once `page`'s document (of `loader`) has fired its load event, or its load
    /// was aborted: now, or then ([`Browser::start_dictionary_fetches`]); not if another document
    /// has replaced it by then. Its callers bound how many wait (`MAX_PRELOADS` links, as many
    /// headers).
    fn after_load(&mut self, page: FrameKey, loader: &crate::LoaderId, fetch: impl FnOnce(&mut Browser) + 'static) {
        let Some(mut doc) = self.doc_mut(page) else { return };
        if doc.main_frame.loader_id != *loader {
            return;
        }
        let loader = loader.clone();
        let fetch = move |b: &mut Browser| {
            if b.doc(page).is_some_and(|d| d.main_frame.loader_id == loader) {
                fetch(b);
            }
        };
        if !doc.main_frame.loaded {
            doc.preloads.dictionaries.push(Box::new(fetch));
            return;
        }
        drop(doc);
        self.scheduler().post(TaskSource::Networking, fetch);
    }

    /// The document's load event fired (or `window.stop()` aborted its load): the compression
    /// dictionaries waiting for it are fetched.
    pub(crate) fn start_dictionary_fetches(&mut self, page: FrameKey) {
        let fetches = match self.doc_mut(page) {
            Some(mut doc) => std::mem::take(&mut doc.preloads.dictionaries),
            None => return,
        };
        for fetch in fetches {
            self.scheduler().post(TaskSource::Networking, fetch);
        }
    }

    /// Prefetches `url` for the link (`<link rel=prefetch>`), or joins the document's fetch of
    /// the URL: the link gets `load` or `error` in a later task either way.
    fn prefetch_link(&mut self, page: FrameKey, frame: &crate::Frame, url: String, target: PrefetchTarget) {
        let PrefetchTarget { node, hold, bindings, crossorigin, referrer_policy, referrer, prefetch_dest } = target;
        let doc_id = bindings.document();
        let event_bindings = bindings.clone();
        let waiter: PrefetchWaiter = Box::new(move |_: &mut Browser, ok: bool| {
            let _hold = hold;
            if event_bindings.is_disposed() || event_bindings.document() != doc_id {
                return;
            }
            pyro_webapi::lifecycle::resource_loaded(&event_bindings, node, ok);
        });
        let fetched = {
            let Some(mut doc) = self.doc_mut(page) else { return };
            let prefetches = &mut doc.preloads.prefetches;
            let full = prefetches.len() >= MAX_PRELOADS;
            match prefetches.get_mut(&url) {
                Some(PrefetchEntry::Pending(waiters)) => {
                    waiters.push(waiter);
                    return;
                }
                Some(PrefetchEntry::Done) => Some(waiter),
                // Bounded: past the limit a new URL is not prefetched (a hint, not a request).
                None if full => return,
                None => {
                    prefetches.insert(url.clone(), PrefetchEntry::Pending(vec![waiter]));
                    None
                }
            }
        };
        if let Some(waiter) = fetched {
            self.scheduler().post(TaskSource::Networking, move |b| waiter(b, true));
            return;
        }
        let finish_url = url.clone();
        let loader = frame.loader_id.clone();
        let start = std::time::Instant::now();
        let prefetch_initiator = bindings.dom.borrow().resource_initiator(node).map(str::to_owned);
        let finish = move |b: &mut Browser, result: Result<crate::Resource, String>| {
            // Any response loads (a 404 or 500 too, as Chrome); a network error (CORS, CSP) is
            // an error.
            let ok = result.is_ok();
            if bindings.is_disposed() || bindings.document() != doc_id {
                return;
            }
            // A CSP block never reached the network: its entry has no response (Chrome reports
            // one with nothing transferred).
            if let Err(e) = &result {
                if e.starts_with(pyro_net::csp::BLOCKED_BY_CSP) {
                    bindings.queue_resource_timing(pyro_webapi::resource_timing::FetchReport {
                        url: finish_url.clone(),
                        initiator: pyro_webapi::resource_timing::Initiator::Link,
                        initiator_url: bindings.dom.borrow().resource_initiator(node).map(str::to_owned).unwrap_or_else(|| bindings.document_url()),
                        start,
                        end: std::time::Instant::now(),
                        response: None,
                        render_blocking: false,
                    });
                }
            }
            let waiters = match b.doc_mut(page) {
                Some(mut doc) if doc.main_frame.loader_id == loader => {
                    match doc.preloads.prefetches.remove(&finish_url) {
                        Some(PrefetchEntry::Pending(waiters)) => {
                            if ok {
                                doc.preloads.prefetches.insert(finish_url.clone(), PrefetchEntry::Done);
                            }
                            waiters
                        }
                        Some(PrefetchEntry::Done) => {
                            doc.preloads.prefetches.insert(finish_url.clone(), PrefetchEntry::Done);
                            Vec::new()
                        }
                        None => Vec::new(),
                    }
                }
                _ => Vec::new(),
            };
            for waiter in waiters {
                waiter(b, ok);
            }
        };
        // Mixed content: a secure document does not prefetch a URL that is not potentially
        // trustworthy (Chrome blocks it; WPT mixed-content `link-prefetch-tag`). Secure: its
        // origin is https:, or for an opaque one (a data: frame) its nearest ancestor's with an
        // origin, as `frame_ancestors_block` walks them. (The network client's mixed-content list
        // leaves prefetches out.)
        let mut origin = frame.origin.clone();
        let mut next = frame.parent.clone();
        while origin == "null" {
            let Some(id) = next.take() else { break };
            let Some(ancestor) = self.frame(page.page, &id) else { break };
            origin = ancestor.origin;
            next = ancestor.parent;
        }
        if origin.starts_with("https:")
            && pyro_net::Url::parse(&url).is_ok_and(|u| !pyro_net::secure_context::is_potentially_trustworthy_url(&u))
        {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("net::ERR_BLOCKED_BY_CLIENT".into())));
            return;
        }
        let Some(resource_loader) = self.loader_for(page) else {
            self.scheduler().post(TaskSource::Networking, move |b| finish(b, Err("no resource loader".into())));
            return;
        };
        let mut request = FetchRequest {
            csp: None,
            required_csp: None,
            required_connection_allowlist: None,
            initiator_origin: None,
            purpose: prefetch_dest.map(crate::loader::Purpose::PrefetchAs),
            // Low priority: never ahead of the parser's requests.
            parser_priority: false,
            render_blocking: false,
            credentials: None,
            post: None,
            url,
            kind: ResourceKind::Prefetch,
            page: page.page,
            referrer,
            referrer_policy,
            frame_id: Some(frame.id.0.clone()),
            loader_id: Some(frame.loader_id.0.clone()),
            crossorigin,
            initiator: Some(pyro_webapi::resource_timing::Initiator::Link),
            module: None,
            part: None,
            accept_signature: None,
            ch_width: None,
            integrity: None,
            initiator_url: prefetch_initiator,
        };
        // CSP: default-src or any fetch directive (`RequestDest::Prefetch`), with the link's
        // nonce.
        let Some(finish) = self.element_csp_check(page, &mut request, node, Box::new(finish)) else { return };
        // The fetch outlives the link and does not delay the document's load event.
        if let Some(cancel) = self.fetch_document_resource(page, &resource_loader, request, finish) {
            cancel.disarm();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{link_header_fetches, InlineNonce};
    use crate::ResourceKind;

    #[test]
    fn the_inline_nonce_is_the_one_every_nonced_inline_script_had() {
        let mut nonce = InlineNonce::default();
        assert_eq!(nonce.get(), None);
        // A script without a nonce changes nothing.
        nonce.note("");
        assert_eq!(nonce.get(), None);
        nonce.note("abc");
        assert_eq!(nonce.get(), Some("abc"));
        nonce.note("");
        nonce.note("abc");
        assert_eq!(nonce.get(), Some("abc"));
        // A different one clears it for good.
        nonce.note("xyz");
        assert_eq!(nonce.get(), None);
        nonce.note("abc");
        assert_eq!(nonce.get(), None);
    }

    #[test]
    fn a_preload_fetches_only_a_known_destination_and_a_handled_type() {
        use super::{preload_destination, preload_type_supported};
        assert_eq!(preload_destination(Some("script")), Some(ResourceKind::Script));
        assert_eq!(preload_destination(Some("StYlE")), Some(ResourceKind::Stylesheet));
        assert_eq!(preload_destination(Some("IMAGE")), Some(ResourceKind::Image));
        // U+017F is no ASCII `s`; audio, video, json and the rest are no preload destination here.
        for as_ in [Some("\u{17f}cript"), Some("video"), Some("audio"), Some("json"), Some("document"), Some(""), None] {
            assert_eq!(preload_destination(as_), None, "{as_:?}");
        }
        assert!(preload_type_supported(ResourceKind::Script, None));
        assert!(preload_type_supported(ResourceKind::Script, Some("")));
        assert!(preload_type_supported(ResourceKind::Script, Some("Text/JavaScript; charset=utf-8")));
        assert!(!preload_type_supported(ResourceKind::Script, Some("text/not-javascript")));
        assert!(!preload_type_supported(ResourceKind::Image, Some("not-a-mime")));
        assert!(!preload_type_supported(ResourceKind::Image, Some("image/unknown")));
        assert!(preload_type_supported(ResourceKind::Image, Some("image/png")));
        assert!(preload_type_supported(ResourceKind::Font, Some("font/otf")));
        assert!(!preload_type_supported(ResourceKind::Font, Some("font/not-a-font")));
        assert!(preload_type_supported(ResourceKind::Stylesheet, Some("text/css")));
        assert!(!preload_type_supported(ResourceKind::Stylesheet, Some("text/plain")));
        assert!(preload_type_supported(ResourceKind::Track, Some("text/vtt")));
        assert!(preload_type_supported(ResourceKind::Fetch, Some("anything/at-all")));
        let base = url::Url::parse("https://example.test/").unwrap();
        let links = link_header_fetches(
            std::iter::once("</a.js>; rel=preload; as=script; type=text/foobar, </b.js>; rel=preload; as=script; type=text/javascript"),
            &base,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].href.as_deref(), Some("/b.js"));
    }

    #[test]
    fn link_headers_follow_the_link_element_rules() {
        let base = url::Url::parse("https://example.test/dir/page").unwrap();
        let header = "</a.js>; rel=preload; as=script; integrity=\"sha256-x\", </nope>; rel=preload, </bad>; rel=preload; as=bogus, \
                      </f.woff2>; rel=preload; as=font; crossorigin, </m.js>; rel=modulepreload; media=\"(min-width: 10px)\", \
                      <>; rel=preload; as=image; imagesrcset=\"i1.png 1x, i2.png 2x\", </a.js>; rel=preload; as=script; integrity=\"sha256-x\"";
        let links = link_header_fetches(std::iter::once(header), &base);
        let kinds: Vec<_> = links.iter().map(|l| l.kind).collect();
        // The preloads without an `as` (or an unknown one) and the repeated one are dropped.
        assert_eq!(kinds, [ResourceKind::Script, ResourceKind::Font, ResourceKind::ModuleScript, ResourceKind::Image]);
        assert_eq!(links[0].integrity.as_deref(), Some("sha256-x"));
        assert_eq!(links[1].crossorigin.as_deref(), Some(""));
        assert_eq!(links[2].media.as_deref(), Some("(min-width: 10px)"));
        assert_eq!(links[3].href, None);
        assert_eq!(links[3].srcset.as_deref(), Some("i1.png 1x, i2.png 2x"));
    }
}
