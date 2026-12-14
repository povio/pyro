//! Resource Timing: the document's `PerformanceResourceTiming` entries.
//!
//! A fetch of the document (fetch, XHR, EventSource, beacon here; scripts,
//! stylesheets, images, preloads and iframes in pyro-browser's loader) is
//! reported once it ends as a [`FetchReport`]: plain `Instant`s from pyro-net
//! and a few numbers. [`PageDom::add_resource_timing`] turns it into a
//! [`ResourceEntry`] (milliseconds since the time origin, Timing-Allow-Origin
//! applied) and pushes it into the document's buffer, [`ResourceTimings`].
//! No JS object is made then: pyro-browser wraps entries when a script reads
//! the timeline, and hands each new one to observers only while some
//! `PerformanceObserver` watches (a listener installed here).
//!
//! The buffer follows Resource Timing: [`DEFAULT_BUFFER_SIZE`] entries, a
//! secondary buffer while it is full, and a `resourcetimingbufferfull` event
//! (queued once) at the document's `Performance` objects that may make room
//! (`setResourceTimingBufferSize`, `clearResourceTimings`) before the rest
//! is dropped.

use crate::event::{EventCore, EventInterface};
use crate::page::PageDom;
use pyro_dom::events::TargetKey;
use pyro_net::{ResponseEvent, ResponseSink};
use rustc_hash::FxHashMap;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Entries the buffer holds until `setResourceTimingBufferSize`.
pub const DEFAULT_BUFFER_SIZE: usize = 250;
/// Entries waiting in the secondary buffer for the buffer full event; more
/// are dropped at once (a page can start any number of fetches in a task).
const MAX_SECONDARY: usize = 1024;
/// Resource Timing's stand-in for the response header size in
/// `transferSize`.
const HEADER_SIZE: u64 = 300;

/// `PerformanceResourceTiming.initiatorType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Initiator {
    Fetch,
    XmlHttpRequest,
    Beacon,
    Script,
    Link,
    Css,
    Img,
    Imageset,
    Iframe,
    Frame,
    Input,
    Image,
    Embed,
    Object,
    Video,
    Audio,
    Track,
    Ping,
    Body,
    Navigation,
    EarlyHints,
    Other,
}

impl Initiator {
    pub fn as_str(self) -> &'static str {
        match self {
            Initiator::Fetch => "fetch",
            Initiator::XmlHttpRequest => "xmlhttprequest",
            Initiator::Beacon => "beacon",
            Initiator::Script => "script",
            Initiator::Link => "link",
            Initiator::Css => "css",
            Initiator::Img | Initiator::Imageset => "img",
            Initiator::Iframe => "iframe",
            Initiator::Frame => "frame",
            Initiator::Input => "input",
            Initiator::Image => "image",
            Initiator::Embed => "embed",
            Initiator::Object => "object",
            Initiator::Video => "video",
            Initiator::Audio => "audio",
            Initiator::Track => "track",
            Initiator::Ping => "ping",
            Initiator::Body => "body",
            Initiator::Navigation => "navigation",
            Initiator::EarlyHints => "early-hints",
            Initiator::Other => "other",
        }
    }
}

/// The initiator type of an image-like fetch an element started (Resource Timing: the element's
/// local name where it has one of its own): `<input type=image>` is "input", an SVG `<image>`
/// "image", a `<video poster>` "video", `<object>` "object", `<embed>` "embed"; `<img>` (and a
/// `<picture>`'s) "img"; anything else the caller's `fallback`.
pub fn element_initiator(dom: &pyro_dom::Dom, node: pyro_dom::NodeId, fallback: Initiator) -> Initiator {
    let Ok(el) = dom.element(node) else { return fallback };
    let svg = &*el.name.ns == "http://www.w3.org/2000/svg";
    match (&*el.name.local, svg) {
        ("img", false) => {
            let has_srcset = dom.get_attribute(node, "srcset").ok().flatten().is_some();
            let in_picture = dom
                .parent_element(node)
                .ok()
                .flatten()
                .and_then(|p| dom.element(p).ok())
                .is_some_and(|p| p.is_html() && &*p.name.local == "picture");
            if has_srcset || in_picture { Initiator::Imageset } else { Initiator::Img }
        }
        ("input", false) => Initiator::Input,
        ("image", true) => Initiator::Image,
        ("video", false) => Initiator::Video,
        ("object", false) => Initiator::Object,
        ("embed", false) => Initiator::Embed,
        _ => fallback,
    }
}

/// A finished fetch as the network saw it (sent from the I/O thread).
#[derive(Clone, Debug)]
pub struct FetchReport {
    /// The request's URL (the entry's `name`; redirects do not change it).
    pub url: String,
    pub initiator: Initiator,
    /// Resource Timing `initiatorUrl`: the URL of the document, stylesheet, or script that
    /// triggered this fetch (empty string when unknown/not applicable).
    pub initiator_url: String,
    /// When the document started the fetch (`startTime`).
    pub start: Instant,
    /// When the body was complete or the fetch failed (`responseEnd`).
    pub end: Instant,
    /// `None`: a network error.
    pub response: Option<ReportedResponse>,
    pub render_blocking: bool,
}

/// The response part of a [`FetchReport`].
#[derive(Clone, Debug, Default)]
pub struct ReportedResponse {
    pub timing: pyro_net::NetTiming,
    pub status: u16,
    /// A `no-cors` cross-origin response: status and type are hidden.
    pub opaque: bool,
    /// The response passed a CORS check (`ResponseKind::Cors`): body sizes are exposed even without TAO.
    pub cors_same_origin: bool,
    pub from_cache: bool,
    /// A navigation's response was a speculation-rules prefetch's (`deliveryType`
    /// "navigational-prefetch").
    pub prefetched: bool,
    pub protocol: Option<pyro_net::http::Version>,
    pub mime: String,
    pub encoded: u64,
    pub decoded: u64,
    pub server_timing: Vec<crate::server_timing::Metric>,
    /// `contentEncoding` as Resource Timing exposes it (TAO-checked, see [`content_encoding`]).
    pub content_encoding: &'static str,
    /// A navigation went through redirects of another origin and every one of them passed the
    /// Timing-Allow-Origin check for the destination origin (Fetch "timing allow passed" with the
    /// navigation's destination, HTML "create the navigation timing entry"): Navigation Timing then
    /// exposes the redirect fields it hides otherwise.
    pub redirects_exposed: bool,
    /// Whether the final URL after redirects uses HTTPS (`None` when unknown, e.g. unit tests).
    pub final_is_https: Option<bool>,
}

/// Resource Timing's `contentEncoding` of a response's `Content-Encoding` header lines: the
/// lowercase token when it is one Chromium knows ("gzip", "deflate", "br", "zstd", "dcb",
/// "dcz"), "multiple" for a list of several (an empty item, as in `gzip, `, counts), "@unknown" for
/// any other single value, and "" when there is none (an empty value counts as none).
pub fn content_encoding(headers: &pyro_net::http::HeaderMap) -> &'static str {
    let tokens: Vec<String> = headers
        .get_all(pyro_net::http::header::CONTENT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .collect();
    match tokens.as_slice() {
        [] => "",
        [one] if one.is_empty() => "",
        [one] => match one.as_str() {
            "gzip" | "x-gzip" => "gzip",
            "deflate" => "deflate",
            "br" => "br",
            "zstd" => "zstd",
            "dcb" => "dcb",
            "dcz" => "dcz",
            _ => "@unknown",
        },
        _ => "multiple",
    }
}

/// MIME Sniffing "minimize a supported MIME type" for Resource Timing's `contentType`.
fn minimize_content_type(mime: &str) -> String {
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if essence.is_empty() {
        return String::new();
    }
    if pyro_net::is_javascript_mime(&essence) {
        return "text/javascript".to_owned();
    }
    if pyro_net::is_json_mime(&essence) {
        return "application/json".to_owned();
    }
    if essence == "image/svg+xml" {
        return "image/svg+xml".to_owned();
    }
    if essence == "text/xml"
        || essence == "application/xml"
        || essence.split_once('/').is_some_and(|(_, sub)| sub.ends_with("+xml"))
    {
        return "application/xml".to_owned();
    }
    if is_supported_mime_type(&essence) {
        essence
    } else {
        String::new()
    }
}

fn is_supported_mime_type(essence: &str) -> bool {
    matches!(
        essence,
        "text/html"
            | "text/css"
            | "text/plain"
            | "text/csv"
            | "text/vtt"
            | "text/cache-manifest"
            | "text/event-stream"
            | "text/markdown"
            | "text/tab-separated-values"
            | "text/rtf"
            | "image/png"
            | "image/apng"
            | "image/jpeg"
            | "image/pjpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "image/x-ms-bmp"
            | "image/x-icon"
            | "image/vnd.microsoft.icon"
            | "image/avif"
            | "image/jxl"
            | "image/heic"
            | "image/heif"
            | "image/tiff"
            | "image/x-xbitmap"
            | "audio/mpeg"
            | "audio/mp3"
            | "audio/mp4"
            | "audio/ogg"
            | "audio/opus"
            | "audio/wav"
            | "audio/wave"
            | "audio/x-wav"
            | "audio/webm"
            | "audio/flac"
            | "audio/aac"
            | "audio/midi"
            | "audio/x-midi"
            | "audio/basic"
            | "audio/aiff"
            | "audio/x-aiff"
            | "video/mp4"
            | "video/ogg"
            | "video/webm"
            | "video/mpeg"
            | "video/quicktime"
            | "video/x-msvideo"
            | "video/3gpp"
            | "video/3gpp2"
            | "font/ttf"
            | "font/otf"
            | "font/woff"
            | "font/woff2"
            | "font/sfnt"
            | "font/collection"
            | "application/pdf"
            | "application/postscript"
            | "application/ogg"
            | "application/wasm"
            | "application/octet-stream"
            | "application/font-woff"
            | "application/font-woff2"
            | "application/font-sfnt"
            | "application/x-font-woff"
            | "application/x-font-ttf"
            | "application/x-font-truetype"
            | "application/x-font-opentype"
            | "application/x-font-otf"
            | "application/vnd.ms-fontobject"
            | "application/x-www-form-urlencoded"
            | "application/zip"
            | "application/gzip"
            | "application/x-gzip"
            | "application/x-shockwave-flash"
            | "multipart/form-data"
            | "multipart/byteranges"
            | "multipart/mixed"
    )
}

impl ReportedResponse {
    pub fn of(head: &pyro_net::ResponseHead) -> ReportedResponse {
        Self::from_head(head, head.timing.timing_allow_checked && !head.timing.timing_allow_failed)
    }

    /// The committed document's own final response. A parent's iframe
    /// resource entry uses the requesting parent's TAO result instead.
    pub fn for_navigation(head: &pyro_net::ResponseHead) -> ReportedResponse {
        Self::from_head(head, true)
    }

    fn from_head(head: &pyro_net::ResponseHead, allow_metrics: bool) -> ReportedResponse {
        let opaque = matches!(head.kind, pyro_net::ResponseKind::Opaque | pyro_net::ResponseKind::OpaqueRedirect);
        ReportedResponse {
            timing: head.timing,
            status: head.status.as_u16(),
            opaque,
            cors_same_origin: head.kind == pyro_net::ResponseKind::Cors,
            from_cache: head.from_cache,
            prefetched: false,
            protocol: Some(head.protocol),
            mime: if opaque { String::new() } else { head.mime.clone() },
            encoded: 0,
            decoded: 0,
            server_timing: if allow_metrics { crate::server_timing::parse(&head.headers) } else { Vec::new() },
            // Chrome exposes it for a response that passed the CORS check too, without
            // Timing-Allow-Origin (WPT resource-timing/content-encoding run_cross_origin_allowed_test).
            content_encoding: if (allow_metrics || head.kind == pyro_net::ResponseKind::Cors) && !opaque {
                content_encoding(&head.headers)
            } else {
                ""
            },
            redirects_exposed: false,
            final_is_https: Some(head.url.scheme() == "https"),
        }
    }
}

/// One `PerformanceResourceTiming` entry; times in milliseconds since the
/// document's time origin, 0 where hidden or not applicable.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourceEntry {
    /// Unique among the document's entries (wrapper identity).
    pub seq: u64,
    pub name: String,
    pub initiator: &'static str,
    pub initiator_url: String,
    pub start: f64,
    pub redirect_start: f64,
    pub redirect_end: f64,
    /// A service worker's `fetch` handling began (0: none saw the fetch).
    pub worker_start: f64,
    /// A `Critical-CH` response made the agent send the navigation again (0: none did).
    pub critical_ch_restart: f64,
    pub fetch_start: f64,
    pub domain_lookup_start: f64,
    pub domain_lookup_end: f64,
    pub connect_start: f64,
    pub connect_end: f64,
    pub secure_connection_start: f64,
    pub request_start: f64,
    pub first_interim_response_start: f64,
    pub final_response_headers_start: f64,
    pub response_start: f64,
    pub response_end: f64,
    pub transfer_size: u64,
    pub encoded_body_size: u64,
    pub decoded_body_size: u64,
    pub response_status: u16,
    pub redirect_count: u16,
    pub next_hop_protocol: &'static str,
    pub content_type: String,
    pub content_encoding: &'static str,
    pub render_blocking: bool,
    pub delivery_type: &'static str,
    pub worker_router_evaluation_start: f64,
    pub worker_cache_lookup_start: f64,
    pub worker_matched_router_source: &'static str,
    pub worker_final_router_source: &'static str,
    pub server_timing: Vec<crate::server_timing::Metric>,
}

impl ResourceEntry {
    pub fn duration(&self) -> f64 {
        self.response_end - self.start
    }
}

fn protocol_name(v: pyro_net::http::Version) -> &'static str {
    match v {
        pyro_net::http::Version::HTTP_09 => "http/0.9",
        pyro_net::http::Version::HTTP_10 => "http/1.0",
        pyro_net::http::Version::HTTP_11 => "http/1.1",
        pyro_net::http::Version::HTTP_2 => "h2",
        pyro_net::http::Version::HTTP_3 => "h3",
        _ => "",
    }
}

/// The entry of `report`, with `base` (an `Instant`) at `base_ms` on the
/// document's clock. Times are floored to 100 microseconds as
/// `performance.now()` is, and never go backwards along the fetch.
/// A response that failed the Timing-Allow-Origin check keeps only its
/// start, `fetchStart` and end ("opaque timing info").
pub fn entry_of(report: &FetchReport, base: Instant, base_ms: f64) -> ResourceEntry {
    entry_with_clock(report, |t: Instant| {
        let at = match t.checked_duration_since(base) {
            Some(after) => base_ms + after.as_secs_f64() * 1000.0,
            None => base_ms - base.duration_since(t).as_secs_f64() * 1000.0,
        };
        (at.max(0.0) * 10.0).floor() / 10.0
    })
}

fn entry_with_clock(report: &FetchReport, ms: impl Fn(Instant) -> f64) -> ResourceEntry {
    let start = ms(report.start);
    let end = ms(report.end).max(start);
    let mut e = ResourceEntry {
        name: report.url.clone(),
        initiator: report.initiator.as_str(),
        initiator_url: report.initiator_url.clone(),
        start,
        fetch_start: start,
        response_end: end,
        render_blocking: report.render_blocking,
        ..Default::default()
    };
    let Some(r) = &report.response else { return e };
    let t = &r.timing;
    // A step never comes before the one it follows (clamped forward).
    let after = |floor: f64, t: Option<Instant>| t.map_or(floor, |t| ms(t).max(floor));
    // Service Worker Static Routing API timing fields.
    if let Some(eval_start) = t.worker_router_evaluation_start {
        e.worker_router_evaluation_start = ms(eval_start).max(start).max(0.1);
    }
    if let Some(cache_start) = t.worker_cache_lookup_start {
        e.worker_cache_lookup_start = ms(cache_start).max(e.worker_router_evaluation_start).max(start).max(0.1);
    }
    if let Some(matched) = t.worker_matched_router_source {
        e.worker_matched_router_source = matched;
    }
    if let Some(final_src) = t.worker_final_router_source {
        e.worker_final_router_source = final_src;
    }
    // A service worker's fetch handling: `workerStart` lies between `startTime` and `fetchStart`
    // (and `redirectStart`), and is exposed whatever the Timing-Allow-Origin check says.
    if let Some(worker) = t.worker_start {
        e.worker_start = ms(worker).max(e.worker_router_evaluation_start).max(start).max(0.1);
        e.fetch_start = after(e.worker_start, t.fetch_start);
    } else if e.worker_cache_lookup_start > 0.0 {
        e.fetch_start = e.fetch_start.max(e.worker_cache_lookup_start);
    } else if e.worker_router_evaluation_start > 0.0 {
        e.fetch_start = e.fetch_start.max(e.worker_router_evaluation_start);
    }
    if t.redirect_count > 0 {
        e.redirect_start = e.worker_start.max(start);
        e.redirect_end = after(start, t.redirect_end);
        e.fetch_start = after(e.redirect_end, t.fetch_start);
        e.redirect_count = t.redirect_count;
    }
    // Client Hints Infrastructure: the restart happens after the navigation began and before the fetch it
    // starts over (a clock tick apart at least, as the times are floored).
    if let Some(restart) = t.critical_ch_restart {
        e.critical_ch_restart = ms(restart).max(start + 0.1);
        e.fetch_start = after(e.fetch_start.max(e.critical_ch_restart + 0.1), t.fetch_start);
    }
    e.response_status = if r.opaque { 0 } else { r.status };
    e.content_type = if r.opaque { String::new() } else { minimize_content_type(&r.mime) };
    e.content_encoding = r.content_encoding;
    if t.timing_allow_failed {
        // Opaque timing (Resource Timing "mark resource timing" / Fetch "create an opaque timing info"): the page
        // learns not how long a redirect took, so the fetch starts at `startTime` (a visible `workerStart` of the
        // page's own worker still comes first). SECURITY: `fetchStart` was the final hop's start, which leaked
        // the redirect hops' duration past the TAO check. Chrome does the same.
        // Body sizes (encodedBodySize/decodedBodySize) are CORS-protected, not TAO-protected: a CORS-same-origin
        // response exposes them even when Timing-Allow-Origin fails (including on Service Worker passthrough).
        if r.cors_same_origin && !r.opaque {
            e.encoded_body_size = t.stored_encoded_len.unwrap_or(r.encoded);
            e.decoded_body_size = r.decoded;
        }
        e.fetch_start = e.start.max(e.worker_start);
        if e.worker_start > 0.0 {
            e.domain_lookup_start = e.fetch_start;
            e.domain_lookup_end = e.fetch_start;
            e.connect_start = e.fetch_start;
            e.connect_end = e.fetch_start;
            e.request_start = e.fetch_start;
            e.response_start = e.fetch_start;
            e.final_response_headers_start = e.fetch_start;
            if r.final_is_https.unwrap_or_else(|| report.url.starts_with("https:")) {
                e.secure_connection_start = e.fetch_start;
            }
            if !r.from_cache {
                e.transfer_size = HEADER_SIZE;
            }
        }
        e.redirect_start = 0.0;
        e.redirect_end = 0.0;
        e.redirect_count = 0;
        e.critical_ch_restart = 0.0;
        return e;
    }
    e.server_timing.clone_from(&r.server_timing);
    let fetch_start = e.fetch_start;
    match t.connection {
        Some(c) => {
            let (lookup_start, lookup_end) = c.dns.unwrap_or((c.start, c.start));
            e.domain_lookup_start = after(fetch_start, Some(lookup_start));
            e.domain_lookup_end = after(e.domain_lookup_start, Some(lookup_end));
            e.connect_start = e.domain_lookup_end;
            e.connect_end = after(e.connect_start, Some(c.end));
            if c.secure {
                e.secure_connection_start = after(e.connect_start, Some(c.tcp_end)).min(e.connect_end);
            }
        }
        None => {
            e.domain_lookup_start = fetch_start;
            e.domain_lookup_end = fetch_start;
            e.connect_start = fetch_start;
            e.connect_end = fetch_start;
            if r.final_is_https.unwrap_or_else(|| report.url.starts_with("https:")) {
                e.secure_connection_start = fetch_start;
            }
        }
    }
    e.request_start = after(e.connect_end, t.request_start);
    let final_start = after(e.request_start, t.response_start);
    if let Some(interim) = t.first_interim_response_start {
        let interim_ms = after(e.request_start, Some(interim));
        e.first_interim_response_start = interim_ms;
        e.final_response_headers_start = final_start.max(interim_ms);
        e.response_start = interim_ms;
    } else {
        e.first_interim_response_start = 0.0;
        e.final_response_headers_start = final_start;
        e.response_start = final_start;
    }
    e.response_end = e.response_end.max(e.final_response_headers_start);
    // A stored response (a hit, or a 304's) reports the size it had when it came over the network;
    // `transferSize` counts only what this fetch moved (nothing for a hit, headers for a 304).
    // An opaque (`no-cors`) response never exposes body sizes even if `Timing-Allow-Origin` passed.
    let body_exposed = !r.opaque;
    e.encoded_body_size = if body_exposed { t.stored_encoded_len.unwrap_or(r.encoded) } else { 0 };
    e.decoded_body_size = if body_exposed { r.decoded } else { 0 };
    e.transfer_size = if r.from_cache {
        0
    } else if body_exposed {
        r.encoded + HEADER_SIZE
    } else {
        HEADER_SIZE
    };
    e.next_hop_protocol = match (t.start, r.protocol) {
        (Some(_), Some(p)) => protocol_name(p),
        _ => "",
    };
    e.delivery_type = if r.prefetched {
        "navigational-prefetch"
    } else if t.worker_final_router_source == Some("cache") {
        "cache-storage"
    } else if r.from_cache || t.revalidated {
        "cache"
    } else {
        ""
    };
    if t.worker_final_router_source == Some("cache") {
        e.fetch_start = e.response_start;
    }
    e
}

/// Called with each entry added while some observer watches.
pub type EntryListener = Rc<dyn Fn(&Rc<ResourceEntry>)>;

/// The document's resource timing buffer.
pub struct ResourceTimings {
    buffer: RefCell<Vec<Rc<ResourceEntry>>>,
    secondary: RefCell<VecDeque<Rc<ResourceEntry>>>,
    limit: Cell<usize>,
    /// "resource timing buffer full event pending flag".
    full_pending: Cell<bool>,
    /// Entries that did not make it into the buffer (observers'
    /// `droppedEntriesCount`), including those still waiting in the
    /// secondary buffer.
    dropped: Cell<u64>,
    /// The `Performance` objects of the document's realms (event targets of
    /// `resourcetimingbufferfull`).
    targets: RefCell<Vec<TargetKey>>,
    listener: RefCell<Option<EntryListener>>,
    /// The page is in [`PAGES`] (reports from the I/O thread find it).
    registered: Cell<bool>,
    next_seq: Cell<u64>,
    /// Fetches that ended on the I/O thread, not yet entries: a task adds
    /// them, and so does every read of the timeline first, so a fetch whose
    /// end its consumer has seen is always in the timeline.
    inbox: Inbox,
    /// URLs of in-flight preloads or speculative fetches that have been claimed
    /// by a render-blocking element before their entry was recorded.
    render_blocking_urls: RefCell<rustc_hash::FxHashSet<String>>,
    /// Cross-origin TAO-fail nested navigation reports waiting for the child
    /// navigable's `load` event (Resource Timing fallback timing info).
    pending_nav_fallbacks: Arc<Mutex<Vec<FetchReport>>>,
}

type Inbox = Arc<Mutex<Vec<FetchReport>>>;

impl Default for ResourceTimings {
    fn default() -> Self {
        ResourceTimings {
            buffer: RefCell::new(Vec::new()),
            secondary: RefCell::new(VecDeque::new()),
            limit: Cell::new(DEFAULT_BUFFER_SIZE),
            full_pending: Cell::new(false),
            dropped: Cell::new(0),
            targets: RefCell::new(Vec::new()),
            listener: RefCell::new(None),
            registered: Cell::new(false),
            next_seq: Cell::new(1),
            inbox: Arc::default(),
            render_blocking_urls: RefCell::new(rustc_hash::FxHashSet::default()),
            pending_nav_fallbacks: Arc::default(),
        }
    }
}

impl ResourceTimings {
    /// The buffered entries, in the order they were added (call
    /// [`PageDom::add_finished_fetches`] first).
    pub fn entries(&self) -> Vec<Rc<ResourceEntry>> {
        self.buffer.borrow().clone()
    }
    pub fn is_empty(&self) -> bool {
        self.buffer.borrow().is_empty()
    }
    /// `setResourceTimingBufferSize(n)`: entries over a smaller size stay.
    pub fn set_limit(&self, limit: usize) {
        self.limit.set(limit);
    }
    /// `clearResourceTimings()`.
    pub fn clear(&self) {
        let cleared = std::mem::take(&mut *self.buffer.borrow_mut());
        drop(cleared);
    }
    /// Entries dropped so far (`droppedEntriesCount` of `resource`).
    pub fn dropped(&self) -> u64 {
        self.dropped.get()
    }
    /// A `Performance` object of the document (an event target).
    pub fn add_target(&self, key: TargetKey) {
        self.targets.borrow_mut().push(key);
    }
    pub fn remove_target(&self, key: TargetKey) {
        self.targets.borrow_mut().retain(|k| *k != key);
    }
    /// Observers watch (`Some`) or stopped (`None`).
    pub fn set_listener(&self, listener: Option<EntryListener>) {
        drop(self.listener.replace(listener));
    }
    fn release(&self) {
        drop(self.buffer.take());
        drop(self.secondary.take());
        drop(self.listener.take());
        self.targets.borrow_mut().clear();
        drop(std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner())));
        drop(std::mem::take(&mut *self.pending_nav_fallbacks.lock().unwrap_or_else(|e| e.into_inner())));
    }
}

thread_local! {
    /// Pages whose fetches report from the I/O thread, by `PageDom::id`.
    static PAGES: RefCell<FxHashMap<u64, Weak<PageDom>>> = RefCell::new(FxHashMap::default());
}

impl PageDom {
    /// Match the owner environment's secure-context decision. A window's
    /// hook includes its frame chain; workers use their script's URL.
    pub fn exposes_server_timing(&self) -> bool {
        self.hooks_secure_context().unwrap_or_else(|| {
            self.document_url_parsed().is_some_and(|url| pyro_net::is_potentially_trustworthy_url(&url))
        })
    }

    pub fn resource_timings(&self) -> &ResourceTimings {
        &self.resource_timings
    }

    /// Marks the ResourceTiming entry for `url` as render-blocking when a
    /// speculative fetch or `<link rel=preload>` is claimed by a render-blocking
    /// element.
    pub fn mark_resource_render_blocking(&self, url: &str) {
        let rt = &self.resource_timings;
        {
            let mut inbox = rt.inbox.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(report) = inbox.iter_mut().rev().find(|r| r.url == url && !r.render_blocking) {
                report.render_blocking = true;
                return;
            }
        }
        {
            let mut buf = rt.buffer.borrow_mut();
            if let Some(slot) = buf.iter_mut().rev().find(|e| e.name == url && !e.render_blocking) {
                let mut updated = (**slot).clone();
                updated.render_blocking = true;
                *slot = Rc::new(updated);
                return;
            }
        }
        {
            let mut sec = rt.secondary.borrow_mut();
            if let Some(slot) = sec.iter_mut().rev().find(|e| e.name == url && !e.render_blocking) {
                let mut updated = (**slot).clone();
                updated.render_blocking = true;
                *slot = Rc::new(updated);
                return;
            }
        }
        rt.render_blocking_urls.borrow_mut().insert(url.to_owned());
    }

    /// Emits a deferred cross-origin TAO-fail nested navigation ResourceTiming
    /// entry now that the child navigable's `load` event has fired.
    pub fn flush_nav_fallback_timing(self: &Rc<Self>, url: &str) -> bool {
        let report = {
            let mut pending = self.resource_timings.pending_nav_fallbacks.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(idx) = pending.iter().position(|r| r.url == url) {
                Some(pending.remove(idx))
            } else {
                None
            }
        };
        if let Some(mut report) = report {
            report.end = Instant::now();
            self.add_resource_timing(&report);
            true
        } else {
            false
        }
    }

    /// Queues the report of a fetch that ended on this thread: a task adds
    /// it (the caller may be in the middle of a DOM operation, and adding an
    /// entry can run observers' script).
    pub fn queue_resource_timing(self: &Rc<Self>, report: FetchReport) {
        let first = {
            let mut inbox = self.resource_timings.inbox.lock().unwrap_or_else(|e| e.into_inner());
            inbox.push(report);
            inbox.len() == 1
        };
        if first {
            let page = Rc::downgrade(self);
            self.post_task(Box::new(move || {
                if let Some(page) = page.upgrade() {
                    page.add_finished_fetches();
                }
            }));
        }
    }

    /// Adds the entries of the fetches that ended on the I/O thread and are
    /// not in the timeline yet. Reads of the timeline call it first.
    pub fn add_finished_fetches(self: &Rc<Self>) {
        // Defer draining until the document's time-origin clock is installed
        // (e.g. Early Hints preloads finishing between commit and Window creation).
        if !self.is_disposed() && self.clock_for_entries().is_none() {
            return;
        }
        let reports = {
            let mut inbox = self.resource_timings.inbox.lock().unwrap_or_else(|e| e.into_inner());
            if inbox.is_empty() {
                return;
            }
            std::mem::take(&mut *inbox)
        };
        for report in &reports {
            self.add_resource_timing(report);
        }
        crate::perf::scan::note_fetch_finished(self);
    }

    /// Adds the entry of a finished fetch of this document (Resource Timing
    /// "mark resource timing"). Only HTTP(S) fetches have one.
    pub fn add_resource_timing(self: &Rc<Self>, report: &FetchReport) {
        if self.is_disposed()
            || !(report.url.starts_with("http:")
                || report.url.starts_with("https:")
                || report.url.starts_with("uuid-in-package:")
                || report.url.starts_with("urn:uuid:"))
        {
            return;
        }
        let Some(clock) = self.clock_for_entries() else { return };
        let rt = &self.resource_timings;
        let mut entry = entry_with_clock(report, |at| clock(at));
        if !entry.render_blocking && rt.render_blocking_urls.borrow_mut().remove(&report.url) {
            entry.render_blocking = true;
        }
        if !entry.server_timing.is_empty() && !self.exposes_server_timing() {
            entry.server_timing.clear();
        }
        entry.seq = rt.next_seq.replace(rt.next_seq.get() + 1);
        let entry = Rc::new(entry);
        crate::document_policy::check_guardrails_resource(
            self,
            &report.url,
            entry.response_status,
            &entry.content_type,
            entry.content_encoding,
        );
        if !rt.full_pending.get() && rt.buffer.borrow().len() < rt.limit.get() {
            rt.buffer.borrow_mut().push(entry.clone());
        } else {
            rt.dropped.set(rt.dropped.get() + 1);
            let mut secondary = rt.secondary.borrow_mut();
            if secondary.len() < MAX_SECONDARY {
                secondary.push_back(entry.clone());
            }
            drop(secondary);
            if !rt.full_pending.replace(true) {
                let page = Rc::downgrade(self);
                self.post_task(Box::new(move || {
                    if let Some(page) = page.upgrade() {
                        fire_buffer_full(&page);
                    }
                }));
            }
        }
        let listener = rt.listener.borrow().clone();
        if let Some(listener) = listener {
            listener(&entry);
        }
    }
}

/// Resource Timing "fire a buffer full event": while entries wait, tell the
/// `Performance` objects the buffer is full, then move what fits; the rest
/// is dropped once a round makes no room.
fn fire_buffer_full(page: &Rc<PageDom>) {
    let rt = &page.resource_timings;
    while !rt.secondary.borrow().is_empty() && !page.is_disposed() {
        let before = rt.secondary.borrow().len();
        if rt.buffer.borrow().len() >= rt.limit.get() {
            let targets = rt.targets.borrow().clone();
            for target in targets {
                let event = EventCore::trusted(page, EventInterface::Event, "resourcetimingbufferfull", false, false);
                crate::target::fire(page, target, &event);
            }
        }
        {
            let (mut buffer, mut secondary) = (rt.buffer.borrow_mut(), rt.secondary.borrow_mut());
            while buffer.len() < rt.limit.get() {
                let Some(entry) = secondary.pop_front() else { break };
                buffer.push(entry);
                rt.dropped.set(rt.dropped.get().saturating_sub(1));
            }
        }
        let after = rt.secondary.borrow().len();
        if before <= after {
            let dropped = std::mem::take(&mut *rt.secondary.borrow_mut());
            drop(dropped);
            break;
        }
    }
    rt.full_pending.set(false);
}

pub(crate) fn dispose(page: &PageDom) {
    if page.resource_timings.registered.get() {
        PAGES.with(|pages| pages.borrow_mut().remove(&page.id()));
    }
    page.resource_timings.release();
}

thread_local! {
    /// Propagated script initiator URL for scheduled tasks/microtasks (`setTimeout`,
    /// `setInterval`, `queueMicrotask`, `scheduler.postTask`, `requestAnimationFrame`,
    /// `requestIdleCallback`).
    static TASK_INITIATOR_URL: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Runs `f` with `TASK_INITIATOR_URL` set to `url`, restoring any previous value on exit.
pub fn with_initiator_url<R>(url: Option<String>, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<String>);
    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            TASK_INITIATOR_URL.with(|slot| *slot.borrow_mut() = prev);
        }
    }
    let previous = TASK_INITIATOR_URL.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), url));
    let _guard = Guard(previous);
    f()
}

fn parse_stack_url(frame: &str) -> Option<String> {
    let location = frame.split_once('@').map_or(frame, |(_, location)| location);
    let (rest, _col) = location.rsplit_once(':')?;
    let (url, _line) = rest.rsplit_once(':')?;
    if url.is_empty()
        || url.starts_with("pyro://")
        || url.starts_with("lightpanda://")
        || url.starts_with("init-script:")
        || !url.contains(':')
    {
        return None;
    }
    Some(url.to_owned())
}

fn resolve_initiator_frame_url(s: &pyro_js::Scope<'_>, mut url: String) -> String {
    if url.starts_with("https://opaque.invalid/pyro-sanitized/") {
        if let Ok(page) = crate::target::page_of(s) {
            if let Some(real) = page.resolve_sanitized_script_url(&url) {
                url = real;
            }
        }
    }
    url
}

/// Returns the active script URL acting as initiator right now (`TASK_INITIATOR_URL`, or the
/// bottommost script frame on `s`'s stack or the entry realm's stack).
pub fn current_initiator_url(s: Option<&pyro_js::Scope<'_>>) -> Option<String> {
    if let Some(url) = TASK_INITIATOR_URL.with(|slot| slot.borrow().clone()) {
        return Some(url);
    }
    let from_scope = |scope: &pyro_js::Scope<'_>| -> Option<String> {
        let stack = scope.current_stack().ok()?;
        let raw = stack.lines().rev().find_map(parse_stack_url)?;
        Some(resolve_initiator_frame_url(scope, raw))
    };
    if let Some(scope) = s {
        return from_scope(scope);
    }
    let realm = pyro_js::entry_realm()?;
    let scope = realm.scope().ok()?;
    from_scope(&scope)
}

/// `sink` reporting the fetch it receives to `page`'s timeline when it ends
/// (an aborted fetch has no entry). The report is queued for the page before
/// the sink sees the end, so once the fetch's consumer has seen it, a read
/// of the timeline has the entry. Not an HTTP(S) URL, or a page without a
/// cross-thread poster: `sink` unchanged.
pub fn timed_sink(
    page: &Rc<PageDom>,
    initiator: Initiator,
    url: &pyro_net::Url,
    render_blocking: bool,
    sink: ResponseSink,
) -> ResponseSink {
    timed_sink_with(page, initiator, url, None, render_blocking, true, sink)
}

/// Like [`timed_sink`], with an explicit `initiator_url` (`None` falls back to
/// the currently active script URL or document URL).
pub fn timed_sink_initiated(
    page: &Rc<PageDom>,
    initiator: Initiator,
    url: &pyro_net::Url,
    initiator_url: Option<String>,
    render_blocking: bool,
    sink: ResponseSink,
) -> ResponseSink {
    timed_sink_with(page, initiator, url, initiator_url, render_blocking, true, sink)
}

/// [`timed_sink`] for a consumer whose own page-thread task for the fetch's
/// end calls [`PageDom::add_finished_fetches`] (`fetch()`): the report rides
/// that task instead of posting one of its own.
pub fn timed_sink_carried(
    page: &Rc<PageDom>,
    initiator: Initiator,
    url: &pyro_net::Url,
    sink: ResponseSink,
) -> ResponseSink {
    timed_sink_with(page, initiator, url, None, false, false, sink)
}

/// [`timed_sink_carried`] with an explicit `initiator_url`.
pub fn timed_sink_carried_initiated(
    page: &Rc<PageDom>,
    initiator: Initiator,
    url: &pyro_net::Url,
    initiator_url: Option<String>,
    sink: ResponseSink,
) -> ResponseSink {
    timed_sink_with(page, initiator, url, initiator_url, false, false, sink)
}

fn timed_sink_with(
    page: &Rc<PageDom>,
    initiator: Initiator,
    url: &pyro_net::Url,
    initiator_url: Option<String>,
    render_blocking: bool,
    post: bool,
    mut sink: ResponseSink,
) -> ResponseSink {
    if !matches!(url.scheme(), "http" | "https" | "uuid-in-package" | "urn") || page.is_disposed() {
        return sink;
    }
    let Some(poster) = page.remote_poster() else { return sink };
    if !page.resource_timings.registered.replace(true) {
        PAGES.with(|pages| pages.borrow_mut().insert(page.id(), Rc::downgrade(page)));
    }
    let initiator_url = initiator_url.unwrap_or_else(|| current_initiator_url(None).unwrap_or_else(|| page.document_url()));
    let page_id = page.id();
    let inbox = page.resource_timings.inbox.clone();
    let pending_nav_fallbacks = page.resource_timings.pending_nav_fallbacks.clone();
    let page_origin = page.document_url_parsed().map_or_else(|| "null".to_owned(), |u| u.origin().ascii_serialization());
    // A navigation's response is the frame's, not the document's: another
    // origin's (or one reached through another origin) keeps its status and
    // type to itself.
    let navigation_origin = matches!(initiator, Initiator::Iframe | Initiator::Frame).then(|| page_origin.clone());
    let start = Instant::now();
    let mut defer_to_load = false;
    let mut report = Some(FetchReport {
        url: url.as_str().to_owned(),
        initiator,
        initiator_url,
        start,
        end: start,
        response: None,
        render_blocking,
    });
    Box::new(move |event| {
        match &event {
            ResponseEvent::Response(head) => {
                // Resource Timing: iframes that trigger a download (Content-Disposition: attachment
                // or unhandled application/octet-stream) must not report an entry
                // (WPT resource-timing/iframe-with-download.html).
                if matches!(initiator, Initiator::Iframe | Initiator::Frame) {
                    let is_attachment = head
                        .headers
                        .get(pyro_net::http::header::CONTENT_DISPOSITION)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("attachment"));
                    let is_octet = head
                        .headers
                        .get(pyro_net::http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/octet-stream"));
                    if is_attachment || is_octet {
                        report = None;
                    }
                }
                if let Some(report) = report.as_mut() {
                    let mut response = ReportedResponse::of(head);
                    let status = head.status.as_u16();
                    let is_cross_origin =
                        head.timing.cross_origin_redirect || head.url.origin().ascii_serialization() != page_origin;
                    let is_nested_nav = match initiator {
                        Initiator::Iframe | Initiator::Frame => (200..300).contains(&status) && status != 204 && status != 205,
                        Initiator::Object | Initiator::Embed => {
                            (200..300).contains(&status)
                                && status != 204
                                && status != 205
                                && matches!(
                                    head.mime.as_str(),
                                    "text/html" | "application/xhtml+xml" | "text/plain" | "image/svg+xml" | "text/xml" | "application/xml"
                                )
                        }
                        _ => false,
                    };
                    if is_nested_nav && is_cross_origin && head.timing.timing_allow_failed {
                        defer_to_load = true;
                    }
                    if navigation_origin.as_ref().is_some_and(|origin| {
                        head.timing.cross_origin_redirect || head.url.origin().ascii_serialization() != *origin
                    }) {
                        response.opaque = true;
                        response.mime.clear();
                        response.content_encoding = "";
                    }
                    report.response = Some(response);
                }
            }
            ResponseEvent::Finished { encoded_len, decoded_len } => {
                if let Some(mut report) = report.take() {
                    report.end = Instant::now();
                    if defer_to_load {
                        report.response = None;
                        pending_nav_fallbacks.lock().unwrap_or_else(|e| e.into_inner()).push(report);
                    } else {
                        if let Some(r) = report.response.as_mut() {
                            r.encoded = *encoded_len;
                            r.decoded = *decoded_len;
                        }
                        post_report(post.then_some(&poster), &inbox, page_id, report);
                    }
                }
            }
            ResponseEvent::Failed(error) => {
                if let Some(mut report) = report.take() {
                    if *error != pyro_net::NetError::Aborted {
                        report.end = Instant::now();
                        // A body that cannot be decoded (a `Content-Encoding` its bytes do not match,
                        // or a dictionary that was never offered) failed after a head arrived: the
                        // entry keeps that response's fields, `contentEncoding` among them, as Chrome's
                        // does (WPT resource-timing/content-encoding). Any other failure left no response.
                        match error {
                            pyro_net::NetError::Incomplete { encoded, decoded, .. } => {
                                if let Some(r) = report.response.as_mut() {
                                    r.encoded = *encoded;
                                    r.decoded = *decoded;
                                }
                            }
                            pyro_net::NetError::Decode(_) => {}
                            _ => report.response = None,
                        }
                        post_report(post.then_some(&poster), &inbox, page_id, report);
                    }
                }
            }
            ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. } | ResponseEvent::Data(_) => {}
        }
        sink(event)
    })
}

/// Queues `report` for its page (I/O thread); the first one queued posts the
/// task that adds them, unless the consumer's own task adds them (`None`).
fn post_report(poster: Option<&crate::page::RemotePoster>, inbox: &Inbox, page_id: u64, report: FetchReport) {
    let first = {
        let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
        inbox.push(report);
        inbox.len() == 1
    };
    if let Some(poster) = poster.filter(|_| first) {
        poster(Box::new(move || {
            if let Some(page) = PAGES.with(|pages| pages.borrow().get(&page_id).and_then(Weak::upgrade)) {
                page.add_finished_fetches();
            }
        }));
    }
}

pub(crate) fn push_report(page: &Rc<PageDom>, report: FetchReport) {
    page.resource_timings.inbox.lock().unwrap_or_else(|e| e.into_inner()).push(report);
    page.add_finished_fetches();
}

/// Wraps `sink` to record a `FetchReport` and pass it to `on_report` when the fetch completes
/// (used for dedicated worker main scripts, whose entry belongs to the creator's timeline).
pub(crate) fn timed_sink_callback(
    initiator: Initiator,
    url: &pyro_net::Url,
    initiator_url: String,
    on_report: impl FnOnce(FetchReport) + Send + 'static,
    mut sink: ResponseSink,
) -> ResponseSink {
    if !matches!(url.scheme(), "http" | "https") {
        return sink;
    }
    let start = Instant::now();
    let mut report = Some(FetchReport {
        url: url.as_str().to_owned(),
        initiator,
        initiator_url,
        start,
        end: start,
        response: None,
        render_blocking: false,
    });
    let mut on_report = Some(on_report);
    Box::new(move |event| {
        match &event {
            ResponseEvent::Response(head) => {
                if let Some(report) = report.as_mut() {
                    report.response = Some(ReportedResponse::of(head));
                }
            }
            ResponseEvent::Finished { encoded_len, decoded_len } => {
                if let Some(mut report) = report.take() {
                    report.end = Instant::now();
                    if let Some(r) = report.response.as_mut() {
                        r.encoded = *encoded_len;
                        r.decoded = *decoded_len;
                    }
                    if let Some(cb) = on_report.take() {
                        cb(report);
                    }
                }
            }
            ResponseEvent::Failed(error) => {
                if let Some(mut report) = report.take() {
                    if *error != pyro_net::NetError::Aborted {
                        report.end = Instant::now();
                        match error {
                            pyro_net::NetError::Incomplete { encoded, decoded, .. } => {
                                if let Some(r) = report.response.as_mut() {
                                    r.encoded = *encoded;
                                    r.decoded = *decoded;
                                }
                            }
                            pyro_net::NetError::Decode(_) => {}
                            _ => report.response = None,
                        }
                        if let Some(cb) = on_report.take() {
                            cb(report);
                        }
                    }
                }
            }
            ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. } | ResponseEvent::Data(_) => {}
        }
        sink(event)
    })
}

/// `onresourcetimingbufferfull` of a `Performance` object (`target`).
pub fn buffer_full_handler<'s>(
    s: &pyro_js::Scope<'s>,
    target: &crate::EventTargetData,
) -> pyro_js::JsResult<pyro_js::Value<'s>> {
    crate::target::event_handler(s, target, "resourcetimingbufferfull")
}

pub fn set_buffer_full_handler(
    s: &pyro_js::Scope<'_>,
    target: &crate::EventTargetData,
    value: pyro_js::Value<'_>,
) -> pyro_js::JsResult<()> {
    crate::target::set_event_handler(s, target, "resourcetimingbufferfull", value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn report(url: &str, response: Option<ReportedResponse>) -> (FetchReport, Instant) {
        let base = Instant::now();
        let r = FetchReport {
            url: url.into(),
            initiator: Initiator::Fetch,
            initiator_url: String::new(),
            start: base + Duration::from_millis(10),
            end: base + Duration::from_millis(50),
            response,
            render_blocking: false,
        };
        (r, base)
    }

    #[test]
    fn fetch_start_uses_the_same_clock_bucket_as_the_script() {
        let (mut fetch, origin) = report("https://a.test/x", None);
        let clock = |at| crate::performance::time_since(origin, at);
        let script_start = origin + Duration::from_micros(22301);
        fetch.start = script_start + Duration::from_micros(10);
        fetch.end = origin + Duration::from_micros(22401);
        let entry = entry_with_clock(&fetch, clock);
        assert_eq!(entry.fetch_start, clock(script_start));
        assert_eq!((entry.start, entry.response_end), (22.3, 22.4));
    }

    #[test]
    fn network_phases_in_order() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let timing = pyro_net::NetTiming {
            start: Some(at(10)),
            fetch_start: Some(at(10)),
            connection: Some(pyro_net::ConnectionTiming {
                start: at(11),
                dns: Some((at(11), at(13))),
                tcp_end: at(15),
                secure: true,
                end: at(20),
            }),
            request_start: Some(at(20)),
            response_start: Some(at(30)),
            ..Default::default()
        };
        let response = ReportedResponse {
            timing,
            status: 200,
            protocol: Some(pyro_net::http::Version::HTTP_2),
            mime: "text/plain".into(),
            encoded: 10,
            decoded: 20,
            ..Default::default()
        };
        let (mut r, _) = report("https://a.test/x", Some(response));
        r.start = at(10);
        r.end = at(50);
        let e = entry_of(&r, base, 100.0);
        assert_eq!(e.start, 110.0);
        assert_eq!(e.fetch_start, 110.0);
        assert_eq!((e.domain_lookup_start, e.domain_lookup_end), (111.0, 113.0));
        assert_eq!((e.connect_start, e.secure_connection_start, e.connect_end), (113.0, 115.0, 120.0));
        assert_eq!((e.request_start, e.response_start, e.response_end), (120.0, 130.0, 150.0));
        assert_eq!((e.transfer_size, e.encoded_body_size, e.decoded_body_size), (310, 10, 20));
        assert_eq!((e.next_hop_protocol, e.response_status, e.content_type.as_str()), ("h2", 200, "text/plain"));
        assert_eq!(e.duration(), 40.0);
    }

    #[test]
    fn timing_allow_failure_hides_details() {
        let base = Instant::now();
        let timing = pyro_net::NetTiming {
            start: Some(base),
            fetch_start: Some(base),
            request_start: Some(base + Duration::from_millis(20)),
            response_start: Some(base + Duration::from_millis(30)),
            timing_allow_failed: true,
            ..Default::default()
        };
        let response = ReportedResponse { timing, status: 200, encoded: 5, decoded: 5, ..Default::default() };
        let (r, base) = report("https://b.test/x", Some(response));
        let e = entry_of(&r, base, 0.0);
        assert_eq!((e.start, e.fetch_start, e.response_end), (10.0, 10.0, 50.0));
        assert_eq!((e.request_start, e.response_start, e.connect_start, e.domain_lookup_start), (0.0, 0.0, 0.0, 0.0));
        assert_eq!((e.transfer_size, e.encoded_body_size, e.decoded_body_size), (0, 0, 0));
        assert_eq!(e.next_hop_protocol, "");
    }

    /// A TAO failure behind redirect hops hides how long the redirects took: `fetchStart` is `startTime`
    /// (Resource Timing, opaque timing info).
    #[test]
    fn timing_allow_failure_hides_redirect_duration() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let timing = pyro_net::NetTiming {
            start: Some(at(10)),
            redirect_count: 1,
            redirect_end: Some(at(40)),
            fetch_start: Some(at(40)),
            request_start: Some(at(41)),
            response_start: Some(at(45)),
            timing_allow_failed: true,
            ..Default::default()
        };
        let response = ReportedResponse { timing, status: 200, ..Default::default() };
        let (r, base) = report("https://b.test/x", Some(response));
        let e = entry_of(&r, base, 0.0);
        assert_eq!((e.start, e.fetch_start, e.worker_start), (10.0, 10.0, 0.0));
        assert_eq!((e.redirect_start, e.redirect_end, e.redirect_count), (0.0, 0.0, 0));
    }

    /// A hit or a 304 reports the size its body had when stored, with the transfer it really cost
    /// (WPT resource-timing/sizes-cache, delivery-type).
    #[test]
    fn stored_responses_report_their_encoded_size() {
        let timing = |revalidated| pyro_net::NetTiming {
            start: Some(Instant::now()),
            stored_encoded_len: Some(19),
            revalidated,
            ..Default::default()
        };
        let response = |from_cache, revalidated| ReportedResponse {
            timing: timing(revalidated),
            status: 200,
            from_cache,
            encoded: 0,
            decoded: 19,
            ..Default::default()
        };
        let sizes = |from_cache, revalidated| {
            let (r, base) = report("https://a.test/x", Some(response(from_cache, revalidated)));
            let e = entry_of(&r, base, 0.0);
            (e.encoded_body_size, e.decoded_body_size, e.transfer_size, e.delivery_type)
        };
        assert_eq!(sizes(true, false), (19, 19, 0, "cache"), "a hit moved nothing");
        assert_eq!(sizes(false, true), (19, 19, HEADER_SIZE, "cache"), "a 304 moved the headers");
        assert_eq!(sizes(false, false).3, "");
    }

    /// A cross-origin response without Timing-Allow-Origin shows no sizes and no delivery type
    /// whether it came from the network, the cache or a 304 (the stored size must not leak).
    #[test]
    fn cross_origin_responses_without_tao_expose_no_sizes_or_delivery_type() {
        let response = |from_cache, revalidated| ReportedResponse {
            timing: pyro_net::NetTiming {
                start: Some(Instant::now()),
                stored_encoded_len: Some(19),
                revalidated,
                timing_allow_failed: true,
                ..Default::default()
            },
            status: 200,
            from_cache,
            encoded: 0,
            decoded: 19,
            content_encoding: "gzip",
            ..Default::default()
        };
        for (from_cache, revalidated) in [(false, false), (true, false), (false, true)] {
            let (r, base) = report("https://b.test/x", Some(response(from_cache, revalidated)));
            let e = entry_of(&r, base, 0.0);
            assert_eq!(
                (e.encoded_body_size, e.decoded_body_size, e.transfer_size, e.delivery_type),
                (0, 0, 0, ""),
                "from_cache {from_cache}, revalidated {revalidated}"
            );
        }
    }

    #[test]
    fn network_error_keeps_start_and_end() {
        let (r, base) = report("http://a.test/x", None);
        let e = entry_of(&r, base, 0.0);
        assert_eq!((e.start, e.fetch_start, e.response_end, e.response_status), (10.0, 10.0, 50.0, 0));
    }
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its
/// per-thread state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    PAGES.with(|p| p.borrow_mut().retain(|_, page| page.strong_count() > 0));
    PAGES.with(|p| !p.borrow().is_empty()).then_some("resource_timing::PAGES")
}
