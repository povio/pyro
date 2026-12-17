//! Sub-resources for Blitz: `<link>` sheets come from the snapshot, other
//! URLs (images, fonts, `@import`) go to a [`Fetcher`], which loads them
//! through the page's own network stack (cookies, mocks, HTTP cache). The
//! bytes come back over a channel and are handed to Blitz on the render
//! thread, so decoding never runs on the browser thread.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use blitz_dom::BaseDocument;
use blitz_traits::net::{Bytes, NetHandler, NetProvider, Request};

use crate::Snapshot;

/// Loads a sub-resource the renderer needs. `done` may be called on any
/// thread, at most once; an error renders the resource as missing.
pub trait Fetcher: Send + Sync + 'static {
    fn manages_image_bodies(&self) -> bool { false }
    fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>);
    /// [`Self::fetch`] in CORS mode, credentials only to the same origin ("anonymous", as
    /// `shape-outside` images load): a cross-origin response the CORS check does not pass is an
    /// error. A fetcher that cannot check fails it (the default).
    fn fetch_cors(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
        done(Err(format!("{url}: no CORS fetch")));
    }
    /// [`Self::fetch`] with `options` other than a sub-resource's defaults (a CSS `url()`'s
    /// request URL modifiers): its mode and credentials, integrity metadata, referrer and
    /// referrer policy. A response the CORS check or the integrity check does not pass is an
    /// error. A fetcher that cannot honour them all makes a CORS fetch of the URL when the mode
    /// is "cors" and fails one with integrity metadata (the default).
    fn fetch_with(
        &self,
        url: String,
        options: &blitz_traits::net::FetchOptions,
        done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>,
    ) {
        if options.integrity.is_some() {
            done(Err(format!("{url}: no integrity check")));
        } else if options.cors.is_some() {
            self.fetch_cors(url, done);
        } else {
            self.fetch(url, done);
        }
    }
    /// pyro: [`Self::fetch`], [`Self::fetch_cors`] or [`Self::fetch_with`] as `options` say,
    /// `done` also getting the response's URL after redirects (a style sheet resolves its URLs
    /// against it). A fetcher that does not know it reports `url` (the default).
    /// pyro: whether a render need not wait for `url` (fetched with `options`): an image the
    /// document never fetched itself (a style change since its load), which Chrome paints only once
    /// it has arrived. Its bytes reach the document at a later render of it (the default: none).
    /// pyro: whether a request of the document `client` names (`None`: the snapshot's page
    /// document) may be answered at all, before any sheet or cache lookup: a client that is no
    /// live document of the snapshot gets nothing (the default: all).
    fn admits(&self, _client: Option<&str>) -> bool {
        true
    }
    fn defers(&self, _url: &str, _options: &blitz_traits::net::FetchOptions) -> bool {
        false
    }
    /// pyro: whether `url` (fetched with `options`) came more than `period` after its document
    /// first needed it, by the document's timeline (its layout's and its screenshots' alike):
    /// a `font-display: optional` font is then not used (`NetHandler::block_period`). `None`
    /// (the default): not known, the font is used.
    fn late(&self, _url: &str, _options: &blitz_traits::net::FetchOptions, _period: std::time::Duration) -> Option<bool> {
        None
    }
    fn fetch_final(
        &self,
        url: String,
        options: &blitz_traits::net::FetchOptions,
        done: Box<dyn FnOnce(Result<Fetched, String>) + Send>,
    ) {
        let asked = url.clone();
        let done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send> =
            Box::new(move |r| done(r.map(|body| Fetched { body: body.into(), url: asked, opaque: false, referrer_policy: None, content_dpr: None })));
        if options.is_default() {
            self.fetch(url, done);
        } else if is_plain_cors(options) {
            self.fetch_cors(url, done);
        } else {
            self.fetch_with(url, options, done);
        }
    }
}

/// pyro: a response as [`Fetcher::fetch_final`] reports it.
#[derive(Clone, Debug)]
pub struct Fetched {
    /// The body of a successful response.
    pub body: Arc<Vec<u8>>,
    /// Its URL after redirects.
    pub url: String,
    /// Its tainting is "opaque" (Fetch): a no-cors request that reached another origin at any
    /// hop, though it ended back at the document's.
    pub opaque: bool,
    /// pyro: the `Referrer-Policy` it was served with (a style sheet's requests follow it).
    pub referrer_policy: Option<String>,
    /// pyro: the `Content-DPR` header value, if present.
    pub content_dpr: Option<f32>,
}

struct SharedBody(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBody {
    fn as_ref(&self) -> &[u8] { self.0.as_slice() }
}

/// pyro: whether `options` ask only for a CORS fetch with credentials to the same origin
/// ([`Fetcher::fetch_cors`]).
pub fn is_plain_cors(options: &blitz_traits::net::FetchOptions) -> bool {
    // (Whatever its destination.)
    blitz_traits::net::FetchOptions { destination: Default::default(), ..options.clone() }
        == blitz_traits::net::FetchOptions {
            cors: Some(blitz_traits::net::CorsCredentials::SameOrigin),
            ..Default::default()
        }
}

/// pyro: a response's body and what the response says beyond it ([`Meta`]), in one entry by
/// cache key: they live and go together, so a later render's hit has the response's URL after
/// redirects, tainting and policy, never defaults (as the layout body store keeps them).
type Cache = Arc<Mutex<HashMap<String, (Bytes, Meta)>>>;

/// Bytes fetched for one document (`Snapshot::resource_scope`), reused by
/// later renders of it.
#[derive(Default)]
pub(crate) struct ResourceCache {
    scope: String,
    map: Cache,
}

impl ResourceCache {
    pub(crate) fn scoped(&mut self, scope: &str) -> Cache {
        if scope.is_empty() || scope != self.scope {
            self.scope = scope.to_owned();
            self.map = Cache::default();
        }
        self.map.clone()
    }
}

/// A handler, the URL asked for, the response's URL after redirects, whether its tainting is
/// opaque, the body, and whether the render waits for it (counted in `outstanding`).
type Delivery = (Box<dyn NetHandler>, String, Meta, Bytes, bool);

/// The most threads responses are prepared on ([`Bridge::deliver`]): past these a page of photos
/// gains little, and pages rendered side by side each take their own.

/// pyro: what a response says beyond its body: its URL after redirects, tainting and policy.
#[derive(Clone, Debug)]
pub(crate) struct Meta {
    final_url: String,
    opaque: bool,
    referrer_policy: Option<String>,
    content_dpr: Option<f32>,
    error: Option<String>,
}

impl Meta {
    fn of(url: &str) -> Meta {
        Meta { final_url: url.to_owned(), opaque: false, referrer_policy: None, content_dpr: None, error: None }
    }
    fn blocked(url: &str, error: String) -> Meta {
        Meta { final_url: url.to_owned(), opaque: false, referrer_policy: None, content_dpr: None, error: Some(error) }
    }
}

pub(crate) fn new_cache() -> Cache {
    Cache::default()
}

/// A sub-resource (image or font) that was not yet available in `pyro-layout`'s
/// local cache when Blitz asked for it, held so it can be delivered into the
/// existing `BaseDocument` when the browser finishes downloading it (avoiding
/// a full `forget_document` teardown).
struct PendingRetry {
    url: String,
    options: blitz_traits::net::FetchOptions,
    key: String,
    cacheable: bool,
    handler: Box<dyn NetHandler>,
}

struct Provider {
    /// The page's loader and sheets of the latest snapshot: a mirrored
    /// document keeps its provider across renders.
    fetcher: Mutex<Arc<dyn Fetcher>>,
    /// The page document's own linked sheets by URL.
    sheets: Mutex<HashMap<String, String>>,
    /// pyro: each frame document's own linked sheets by URL, by its client (from the frame
    /// table): a frame's sheet is served only to it, never from the page's map or another
    /// frame's.
    frame_sheets: Mutex<HashMap<String, std::collections::BTreeMap<String, String>>>,
    cache: Cache,
    /// pyro: the client of each frame document's requests, by document id
    /// (`NetProvider::document_client`).
    clients: Mutex<HashMap<usize, String>>,
    tx: Sender<Delivery>,
    outstanding: Arc<AtomicUsize>,
    eager: bool,
    /// When true (`pyro-layout`), failed image/font fetches are retained in
    /// `pending_retries` instead of being permanently failed with empty bytes.
    defer_failed: bool,
    pending_retries: Arc<Mutex<Vec<PendingRetry>>>,
    /// Set when a non-image, non-font fetch failed while `defer_failed` is true
    /// (e.g. `@import` stylesheet or subdocument), signaling that an arrival
    /// should fall back to rebuilding the document.
    non_deferred_failure: Arc<AtomicBool>,
}

impl NetProvider for Provider {
    fn document_client(&self, doc_id: usize, client: String) {
        if let Ok(mut clients) = self.clients.lock() {
            clients.insert(doc_id, client);
        }
    }

    fn fetch(&self, doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.to_string();
        let mut options = request.options;
        // pyro: every request of a frame's document is that document's (the fetcher sends one
        // that names none as the page's).
        if options.client.is_none() {
            options.client = self.clients.lock().ok().and_then(|c| c.get(&doc_id).cloned());
        }
        // pyro: the client is admitted before anything is looked up, sheets and cache included.
        let fetcher = self.fetcher.lock().ok().map(|fetcher| fetcher.clone());
        let admitted = fetcher.as_ref().is_some_and(|f| f.admits(options.client.as_deref()));
        if !admitted {
            self.outstanding.fetch_add(1, Ordering::AcqRel);
            let meta = Meta::of(&url);
            let _ = self.tx.send((handler, url, meta, Bytes::new(), true));
            return;
        }
        // A CORS fetch's body (or one fetched with other options) is cached apart: one fetched
        // without CORS never stands in for it.
        let key = options.cache_key(&url);
        // (A frame document's own sheets come with the snapshot too.)
        let plain = blitz_traits::net::FetchOptions { client: None, ..options.clone() }.is_default();
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        let inline = url.starts_with("data:");
        let fetcher = fetcher.unwrap();
        let cacheable = !inline && !(options.destination == blitz_traits::net::Destination::Image && fetcher.manages_image_bodies());
        let cached = || cacheable.then(|| self.cache.lock().ok()?.get(&key).cloned()).flatten();
        let ready: Option<(Bytes, Meta)> = if !plain {
            cached()
        } else {
            // A sheet's text is decoded already: as UTF-8 behind a byte order
            // mark, Blitz cannot decode it again by an `@charset` it starts with.
            // pyro: only to a style request that names its sheet (its link's), never by URL; a
            // frame document's from its own sheets, the page's from the page's.
            let text = match (&options.sheet, options.destination) {
                (Some(sheet), blitz_traits::net::Destination::Style) => match options.client.as_deref() {
                    Some(client) => self.frame_sheets.lock().ok().and_then(|s| s.get(client)?.get(sheet).cloned()),
                    None => self.sheets.lock().ok().and_then(|s| s.get(sheet).cloned()),
                },
                _ => None,
            };
            // (Its URL is the link's href, the response's after redirects; its tainting the
            // response's, which the key carries.)
            let opaque = options.sheet.as_deref().is_some_and(|sheet| sheet.ends_with(":o"));
            text.map(|text| {
                (Bytes::from(utf8_sheet(&text)), Meta { final_url: url.clone(), opaque, referrer_policy: None, content_dpr: None, error: None })
            })
            .or_else(cached)
        };
        // pyro: a `font-display: optional` font that came after its block period is a failed load
        // (`NetHandler::block_period`, by the document's timeline: `Fetcher::late`).
        let period = handler.block_period();
        let late_fetcher = period.and_then(|_| self.fetcher.lock().ok().map(|f| f.clone()));
        let late = {
            let (url, options) = (url.clone(), options.clone());
            move || match (period, &late_fetcher) {
                (Some(period), Some(fetcher)) => fetcher.late(&url, &options, period) == Some(true),
                _ => false,
            }
        };
        if let Some((bytes, meta)) = ready {
            let bytes = if late() { Bytes::new() } else { bytes };
            let _ = self.tx.send((handler, url, meta, bytes, true));
            return;
        }
        let tx = self.tx.clone();
        let cache = self.cache.clone();
        // pyro: a fetch the render need not wait for (`Fetcher::defers`) is not outstanding: its
        // bytes reach the document at a later settle of it. One-shot overlay documents (`eager`)
        // always wait for every sub-resource since they will not settle again.
        let counted = self.eager || inline || !fetcher.defers(&url, &options);
        if !counted {
            self.outstanding.fetch_sub(1, Ordering::AcqRel);
        }
        let defer_this = self.defer_failed
            && !inline
            && !counted
            && matches!(
                options.destination,
                blitz_traits::net::Destination::Image | blitz_traits::net::Destination::Font
            );
        let pending_retries = self.pending_retries.clone();
        let non_deferred_failure = self.non_deferred_failure.clone();
        let defer_failed = self.defer_failed;
        let outstanding = self.outstanding.clone();
        let retry_options = options.clone();
        let done: Box<dyn FnOnce(Result<Fetched, String>) + Send> = Box::new(move |result| {
            let (bytes, meta) = match result {
                Ok(Fetched { body, url: final_url, opaque, referrer_policy, content_dpr }) => {
                    let bytes = Bytes::from_owner(SharedBody(body));
                    let meta = Meta { final_url, opaque, referrer_policy, content_dpr, error: None };
                    if cacheable {
                        // pyro: the body with its response's metadata, one entry.
                        if let Ok(mut c) = cache.lock() {
                            c.insert(key, (bytes.clone(), meta.clone()));
                        }
                    }
                    if late() { (Bytes::new(), meta) } else { (bytes, meta) }
                }
                // Empty bytes: Blitz's handlers treat it as a failed load, unless
                // `defer_this` keeps the handler to deliver when the resource arrives.
                Err(err) => {
                    let blocked = err.contains("ERR_BLOCKED_BY_CSP");
                    if !blocked && defer_this {
                        if let Ok(mut q) = pending_retries.lock() {
                            q.push(PendingRetry { url, options: retry_options, key, cacheable, handler });
                        }
                        if counted {
                            outstanding.fetch_sub(1, Ordering::AcqRel);
                        }
                        return;
                    }
                    if defer_failed {
                        non_deferred_failure.store(true, Ordering::Release);
                    }
                    let meta = if blocked { Meta::blocked(&url, err) } else { Meta::of(&url) };
                    (Bytes::new(), meta)
                }
            };
            let _ = tx.send((handler, url, meta, bytes, counted));
        });
        fetcher.fetch_final(request.url.to_string(), &options, done);
    }
}

/// pyro: each frame document's sheets in `table` (nested ones too), by its client.
fn frame_sheets(table: &blitz_dom::FrameTable) -> HashMap<String, std::collections::BTreeMap<String, String>> {
    let mut out = HashMap::new();
    let mut stack = vec![table.clone()];
    while let Some(table) = stack.pop() {
        for frame in table.entries.values() {
            out.insert(frame.client.clone(), frame.sheets.clone());
            stack.push(frame.frames.clone());
        }
    }
    out
}

/// `text` as UTF-8 behind a byte order mark, which outranks every other
/// source of a style sheet's encoding (CSS Syntax).
fn utf8_sheet(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + 3);
    bytes.extend_from_slice(b"\xEF\xBB\xBF");
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

pub(crate) struct Bridge {
    provider: Arc<Provider>,
    rx: Receiver<Delivery>,
    outstanding: Arc<AtomicUsize>,
}

impl Bridge {
    pub(crate) fn fetcher(&self) -> Arc<dyn Fetcher> {
        self.provider.fetcher.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub(crate) fn new(snap: &Snapshot, fetcher: Arc<dyn Fetcher>, cache: Cache) -> Bridge {
        Self::new_inner(snap, fetcher, cache, false, false)
    }

    pub(crate) fn new_eager(snap: &Snapshot, fetcher: Arc<dyn Fetcher>, cache: Cache) -> Bridge {
        Self::new_inner(snap, fetcher, cache, true, false)
    }

    pub(crate) fn new_with_defer(
        snap: &Snapshot,
        fetcher: Arc<dyn Fetcher>,
        cache: Cache,
        defer_failed: bool,
    ) -> Bridge {
        Self::new_inner(snap, fetcher, cache, false, defer_failed)
    }

    fn new_inner(
        snap: &Snapshot,
        fetcher: Arc<dyn Fetcher>,
        cache: Cache,
        eager: bool,
        defer_failed: bool,
    ) -> Bridge {
        let (tx, rx) = channel();
        let outstanding = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(Provider {
            fetcher: Mutex::new(fetcher),
            sheets: Mutex::new(snap.sheets.clone()),
            frame_sheets: Mutex::new(frame_sheets(&snap.frames)),
            cache,
            clients: Mutex::default(),
            tx,
            outstanding: outstanding.clone(),
            eager,
            defer_failed,
            pending_retries: Arc::new(Mutex::new(Vec::new())),
            non_deferred_failure: Arc::new(AtomicBool::new(false)),
        });
        Bridge { provider, rx, outstanding }
    }

    /// Re-checks deferred image/font handlers against `fetcher` and delivers any
    /// newly arrived resources directly into the existing document. Returns `true`
    /// if handled incrementally (no rebuild needed), or `false` if a non-deferred
    /// resource (e.g. `@import` stylesheet) previously failed and requires a rebuild.
    pub(crate) fn retry_pending(&self, fetcher: &Arc<dyn Fetcher>) -> bool {
        if self.provider.non_deferred_failure.load(Ordering::Acquire) {
            return false;
        }
        let pending = {
            let Ok(mut q) = self.provider.pending_retries.lock() else { return false };
            if q.is_empty() {
                return true;
            }
            std::mem::take(&mut *q)
        };
        let mut arrived: Vec<Delivery> = Vec::new();
        let mut still_pending: Vec<PendingRetry> = Vec::new();
        for item in pending {
            let slot: Arc<Mutex<Option<Result<Fetched, String>>>> = Arc::new(Mutex::new(None));
            let slot_done = slot.clone();
            fetcher.fetch_final(
                item.url.clone(),
                &item.options,
                Box::new(move |res| {
                    if let Ok(mut s) = slot_done.lock() {
                        *s = Some(res);
                    }
                }),
            );
            let res = slot.lock().ok().and_then(|mut s| s.take());
            match res {
                Some(Ok(Fetched { body, url: final_url, opaque, referrer_policy, content_dpr })) => {
                    let bytes = Bytes::from_owner(SharedBody(body));
                    let meta = Meta { final_url, opaque, referrer_policy, content_dpr, error: None };
                    if item.cacheable {
                        if let Ok(mut c) = self.provider.cache.lock() {
                            c.insert(item.key, (bytes.clone(), meta.clone()));
                        }
                    }
                    let late = item
                        .handler
                        .block_period()
                        .is_some_and(|period| fetcher.late(&item.url, &item.options, period) == Some(true));
                    let bytes = if late { Bytes::new() } else { bytes };
                    arrived.push((item.handler, item.url, meta, bytes, false));
                }
                Some(Err(err)) if err.contains("ERR_BLOCKED_BY_CSP") => {
                    let meta = Meta::blocked(&item.url, err);
                    arrived.push((item.handler, item.url, meta, Bytes::new(), false));
                }
                _ => {
                    if fetcher.defers(&item.url, &item.options) {
                        still_pending.push(item);
                    } else {
                        arrived.push((item.handler, item.url.clone(), Meta::of(&item.url), Bytes::new(), false));
                    }
                }
            }
        }
        if !still_pending.is_empty() {
            if let Ok(mut q) = self.provider.pending_retries.lock() {
                q.extend(still_pending);
            }
        }
        if !arrived.is_empty() {
            self.deliver(arrived);
        }
        true
    }

    /// Serves `snap`'s sheets and fetches through `fetcher` from now on (a
    /// mirrored document's next render).
    pub(crate) fn retarget(&self, snap: &Snapshot, fetcher: Arc<dyn Fetcher>) {
        if let Ok(mut f) = self.provider.fetcher.lock() {
            *f = fetcher;
        }
        if let Ok(mut s) = self.provider.sheets.lock() {
            if *s != snap.sheets {
                s.clone_from(&snap.sheets);
            }
        }
        self.set_frames(&snap.frames);
    }

    /// pyro: the frame table now (its frames' sheets).
    pub(crate) fn set_frames(&self, frames: &blitz_dom::FrameTable) {
        if let Ok(mut s) = self.provider.frame_sheets.lock() {
            if frames.entries.is_empty() && s.is_empty() {
                return;
            }
            *s = frame_sheets(frames);
        }
    }

    pub(crate) fn set_sheets(&self, sheets: HashMap<String, String>) {
        if let Ok(mut s) = self.provider.sheets.lock() {
            *s = sheets;
        }
    }

    pub(crate) fn provider(&self) -> Arc<dyn NetProvider> {
        self.provider.clone()
    }

    /// Resolves the document until no sub-resource is outstanding (styles
    /// can request images and fonts, sheets can request more), or until
    /// `deadline`. Returns the time spent waiting for fetches and the number
    /// of style and layout passes, and whether the latest resource state
    /// was fully resolved with no follow-up style/layout damage.
    ///
    /// The first layout waits for what the document has asked for so far
    /// (sheets, `@font-face` fonts, images), at most `first_layout_wait`
    /// past the sheets, so a page with web fonts is laid out once, with its
    /// fonts, instead of once with fallback fonts and again when they
    /// arrive. Past that wait it lays out with what arrived and goes on
    /// waiting for the rest until `deadline`.
    /// Hands responses to their handlers, in the order they arrived. What handlers can do ahead
    /// of that ([`NetHandler::prepare`]: decoding an image) runs first, on several threads when
    /// there is more than one such job: 100 photos decode in the time of the slowest dozen.
    fn deliver(&self, mut arrived: Vec<Delivery>) {
        let jobs: Vec<_> = arrived.iter_mut().filter_map(|(handler, _, _, bytes, _)| handler.prepare(bytes)).collect();
        if jobs.len() <= 1 {
            jobs.into_iter().for_each(|job| job());
        } else {
            crate::compare::run_parallel(jobs);
        }
        for (handler, url, meta, bytes, counted) in arrived {
            if let Some(error) = meta.error {
                handler.error(url, error);
            } else {
                handler.bytes_meta_dpr(url, meta.final_url, meta.opaque, meta.referrer_policy, meta.content_dpr, bytes);
            }
            if counted {
                self.outstanding.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    pub(crate) fn drain_and_settle(&self, doc: &mut BaseDocument, deadline: Instant) {
        let arrived: Vec<_> = self.rx.try_iter().collect();
        if arrived.is_empty() && self.outstanding.load(Ordering::Acquire) == 0 {
            return;
        }
        self.deliver(arrived);
        self.settle(doc, deadline, Duration::from_millis(50), false);
    }

    pub(crate) fn settle(
        &self,
        doc: &mut BaseDocument,
        deadline: Instant,
        first_layout_wait: Duration,
        style_only: bool,
    ) -> (Duration, u32, bool) {
        let mut waited = Duration::ZERO;
        let mut passes = 0;
        let mut first_layout = Some(Instant::now() + first_layout_wait);
        // pyro: what arrived since the last settle, deferred fetches' bytes included.
        self.deliver(self.rx.try_iter().collect());
        loop {
            let wait_until = first_layout.map_or(deadline, |t| t.min(deadline));
            while self.outstanding.load(Ordering::Acquire) > 0 {
                let t = Instant::now();
                let next = match self.rx.try_recv() {
                    Ok(d) => Ok(d),
                    Err(_) => self.rx.recv_timeout(wait_until.saturating_duration_since(t)),
                };
                waited += t.elapsed();
                match next {
                    // With whatever else has arrived by now.
                    Ok(first) => self.deliver(std::iter::once(first).chain(self.rx.try_iter()).collect()),
                    Err(RecvTimeoutError::Timeout) if first_layout.is_some() && Instant::now() < deadline => {
                        // Lay out with what arrived; keep waiting afterwards.
                        break;
                    }
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                        // Render with what arrived; pending sheets would block
                        // painting, so they are dropped.
                        doc.handle_messages();
                        // Even prior positive passes can precede these newly
                        // handled bytes. The caller must resolve them now.
                        return (waited, passes, false);
                    }
                }
            }
            doc.handle_messages();
            // Taking a sheet can ask for more (fonts, `@import`).
            if first_layout.is_some_and(|t| Instant::now() < t) && self.outstanding.load(Ordering::Acquire) > 0 {
                continue;
            }
            first_layout = None;
            crate::color_profile::with_document_color_profiles(doc, |doc| match style_only {
                true => doc.resolve_style(0.0),
                false => doc.resolve(0.0),
            });
            passes += 1;
            if self.outstanding.load(Ordering::Acquire) == 0 {
                // A resolve may refresh hover after clearing damage, leaving
                // another style pass necessary. Only elide a truly clean pass.
                // For `style_only`, `resolve_style` intentionally leaves layout
                // damage (`damaged_descendants` / `damage`) intact for the next
                // geometry query, so check style cleanliness only.
                let clean = doc.try_root_element().is_some_and(|root| {
                    !root.has_dirty_descendants()
                        && !root.has_snapshot()
                        && (style_only
                            || (!root.has_damaged_descendants()
                                && root.damage().is_some_and(|damage| damage.is_empty())))
                });
                return (waited, passes, clean);
            }
        }
    }
}

#[cfg(test)]
mod cors_tests {
    use super::*;

    /// Answers every fetch with its URL's bytes, recording (URL, CORS).
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, bool)>>);
    impl Fetcher for Arc<Recorder> {
        fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
            self.0.lock().unwrap().push((url.clone(), false));
            done(Ok(b"no-cors".to_vec()));
        }
        fn fetch_cors(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
            self.0.lock().unwrap().push((url.clone(), true));
            done(Err("CORS check failed".into()));
        }
    }

    struct Sink(Arc<Mutex<Vec<Bytes>>>);
    impl NetHandler for Sink {
        fn bytes(self: Box<Self>, _url: String, bytes: Bytes) {
            self.0.lock().unwrap().push(bytes);
        }
    }

    /// A CORS request goes to `fetch_cors`, and a body fetched without CORS for the same URL never
    /// answers it from the cache (nor its failure the other).
    #[test]
    fn cors_requests_are_fetched_and_cached_apart() {
        let recorder = Arc::new(Recorder::default());
        let bridge = Bridge::new(&Snapshot::default(), Arc::new(recorder.clone()), new_cache());
        let provider = bridge.provider();
        let got = Arc::new(Mutex::new(Vec::new()));
        let url = "http://other.test/a.png";
        provider.fetch(0, Request::get(url.parse().unwrap()), Box::new(Sink(got.clone())));
        let mut cors = Request::get(url.parse().unwrap());
        blitz_dom::net::mark_cors(&mut cors);
        provider.fetch(0, cors, Box::new(Sink(got.clone())));
        while let Ok((handler, url, meta, bytes, _)) = bridge.rx.try_recv() {
            handler.bytes_meta(url, meta.final_url, meta.opaque, meta.referrer_policy, bytes);
        }
        assert_eq!(*recorder.0.lock().unwrap(), vec![(url.to_string(), false), (url.to_string(), true)]);
        assert_eq!(*got.lock().unwrap(), vec![Bytes::from_static(b"no-cors"), Bytes::new()]);
    }
}
