//! Private HTTP cache (RFC 9111) owned by one `NetClient`, i.e. one browser
//! context. Its entries never cross contexts and die with the client. The only
//! cross-context storage is the separate, explicit opt-in [`SharedAssetCache`]
//! (off by default), whose eligibility contract is documented there.
//!
//! Supported:
//! - GET only. Keyed by the URL without its fragment, with up to
//!   `MAX_VARIANTS` stored responses per URL, selected by `Vary`.
//! - Freshness from `max-age`, else `Expires` - `Date` (RFC 9111 §4.2.1), and
//!   the age calculation of §4.2.3.
//! - Response directives `no-store` and `no-cache`. `private` is accepted
//!   (this is a private cache).
//! - Request directives `no-store`, `no-cache`, `max-age`, `min-fresh`, `max-stale` and
//!   `only-if-cached` (a miss is then a synthetic 504, §5.2.1.7), `Pragma: no-cache` (§5.4), and
//!   the Fetch cache modes.
//! - Heuristic freshness (§4.2.2): 10% of the time since `Last-Modified`, for a response with no
//!   explicit lifetime whose status is cacheable by default (RFC 9110 §15.1) or that is `public`.
//!   A response carrying `Pragma: no-cache` is always revalidated unless it is `immutable`.
//! - `No-Vary-Search`: a stored response answers a request for any URL equivalent to its own
//!   modulo the variance the response named (`crate::nvs`).
//! - Partitioning by the top-level site of the request (Fetch "HTTP cache partitions"): a
//!   response stored under one site never answers a request made under another.
//! - Revalidation with `ETag`/`Last-Modified` and a 304 header merge (§4.3).
//! - `stale-while-revalidate` (RFC 5861): a stale entry inside the window is
//!   served while the client revalidates it in the background.
//! - Redirects (301, 302, 303, 307, 308 with a `Location`) with an explicit
//!   lifetime: served while fresh, or to `force-cache`/`only-if-cached`, and
//!   the client follows them as it would a network redirect; a stale one is
//!   refetched, never revalidated.
//! - Invalidation by unsafe methods (§4.4).
//! - Byte-bounded with LRU eviction.
//!
//! Deliberately unsupported (such responses are not stored, or are always
//! revalidated, never served unsafely):
//! - serving stale content otherwise (`stale-if-error`);
//! - partial content and `Range`;
//! - redirects without an explicit lifetime;
//! - `Vary: *`;
//! - responses carrying `Set-Cookie`;
//! - persistence across processes.

use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{StatusCode, Version};
use rustc_hash::FxHashMap;
use url::Url;

use crate::nvs::NoVarySearch;
use crate::CacheMode;

const MAX_VARIANTS: usize = 4;
/// Per-entry bookkeeping charged on top of body and header bytes.
const ENTRY_OVERHEAD: usize = 256;
/// `nvs_index` paths tolerated before the keys of evicted entries are swept out of it.
const NVS_PRUNE_MIN: usize = 2048;
/// Keys one `nvs_index` path keeps (the oldest is dropped past it): a page that fetches
/// `/n?x=<random>` from a `No-Vary-Search` response must not grow the list that every lookup under
/// that path scans. A dropped key's entry stays, found by its exact URL only.
const NVS_KEYS_PER_PATH: usize = 64;

/// Parsed `Cache-Control` (plus `Pragma: no-cache` for requests).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Directives {
    pub no_store: bool,
    pub no_cache: bool,
    /// `None`: absent. `Some(None)`: present but invalid or duplicated, which
    /// means stale (RFC 9111 §4.2.1).
    pub max_age: Option<Option<u64>>,
    pub min_fresh: Option<u64>,
    /// Request-only `max-stale` (RFC 9111 §5.2.1.2): `Some(None)` accepts a response of any
    /// staleness, `Some(Some(n))` one at most `n` seconds stale.
    pub max_stale: Option<Option<u64>>,
    pub only_if_cached: bool,
    /// Response-only, for the shared asset cache (RFC 9111 §5.2.2).
    pub public: bool,
    pub private: bool,
    pub s_maxage: Option<Option<u64>>,
    /// Response-only `stale-while-revalidate` seconds (RFC 5861 §3).
    pub stale_while_revalidate: Option<u64>,
    /// Response-only `must-revalidate` (RFC 9111 §5.2.2.2): once stale, the
    /// entry is never served without revalidation (`proxy-revalidate`, its
    /// shared-cache form, matters only where stale entries are served, which
    /// is the private cache).
    pub must_revalidate: bool,
    /// Response-only `immutable` (RFC 8246).
    pub immutable: bool,
}

impl Directives {
    pub fn parse(headers: &HeaderMap, request: bool) -> Directives {
        let mut d = Directives::default();
        let mut any = false;
        for value in headers.get_all(header::CACHE_CONTROL) {
            let Ok(text) = value.to_str() else { continue };
            for part in text.split(',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                any = true;
                let (name, arg) = match part.split_once('=') {
                    Some((n, a)) => (n.trim(), Some(a.trim().trim_matches('"'))),
                    None => (part, None),
                };
                let seconds = || arg.and_then(|a| a.parse::<u64>().ok());
                if name.eq_ignore_ascii_case("no-store") {
                    d.no_store = true;
                } else if name.eq_ignore_ascii_case("no-cache") {
                    // Field-qualified no-cache is treated as unqualified: conservative.
                    d.no_cache = true;
                } else if name.eq_ignore_ascii_case("max-age") {
                    d.max_age = Some(if d.max_age.is_some() { None } else { seconds() });
                } else if !request && name.eq_ignore_ascii_case("s-maxage") {
                    d.s_maxage = Some(if d.s_maxage.is_some() { None } else { seconds() });
                } else if !request && name.eq_ignore_ascii_case("public") {
                    d.public = true;
                } else if !request && name.eq_ignore_ascii_case("stale-while-revalidate") {
                    d.stale_while_revalidate = seconds();
                } else if !request && name.eq_ignore_ascii_case("private") {
                    d.private = true;
                } else if !request && name.eq_ignore_ascii_case("must-revalidate") {
                    d.must_revalidate = true;
                } else if request && name.eq_ignore_ascii_case("min-fresh") {
                    d.min_fresh = seconds();
                } else if request && name.eq_ignore_ascii_case("max-stale") {
                    // A bare `max-stale` takes any staleness; an invalid argument takes none.
                    d.max_stale = Some(if arg.is_none() { None } else { Some(seconds().unwrap_or(0)) });
                } else if !request && name.eq_ignore_ascii_case("immutable") {
                    d.immutable = true;
                } else if request && name.eq_ignore_ascii_case("only-if-cached") {
                    d.only_if_cached = true;
                }
            }
        }
        // RFC 9111 §5.4: Pragma: no-cache only counts when no Cache-Control is present.
        if request && !any {
            let pragma = headers.get_all(header::PRAGMA).iter().filter_map(|v| v.to_str().ok());
            if pragma.flat_map(|v| v.split(',')).any(|p| p.trim().eq_ignore_ascii_case("no-cache")) {
                d.no_cache = true;
            }
        }
        d
    }
}

pub(crate) type PrecomputedMime = std::sync::Arc<(String, Option<String>, Option<String>)>;

/// A stored response returned by a lookup.
#[derive(Clone, Debug)]
pub(crate) struct Cached {
    pub id: u64,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    pub protocol: Version,
    /// The body's size as it came over the network when stored (before decoding): Resource
    /// Timing's `encodedBodySize` of a response served from the cache.
    pub encoded_len: u64,
    /// Precomputed `(mime, charset, multipart_boundary)` of `headers`.
    pub mime_info: Option<PrecomputedMime>,
}

impl Cached {
    /// Conditional request headers for revalidation (RFC 9111 §4.3.1).
    pub fn validators(&self) -> Vec<(HeaderName, HeaderValue)> {
        let mut v = Vec::new();
        if let Some(etag) = self.headers.get(header::ETAG) {
            v.push((header::IF_NONE_MATCH, etag.clone()));
        }
        if let Some(lm) = self.headers.get(header::LAST_MODIFIED) {
            v.push((header::IF_MODIFIED_SINCE, lm.clone()));
        }
        v
    }
}

pub(crate) enum Lookup {
    Miss,
    /// Usable as-is. Headers carry the current `Age`.
    Hit(Cached),
    /// Stored but must be revalidated with these validators first.
    Revalidate(Cached),
    /// Stale, but inside its `stale-while-revalidate` window: usable as-is
    /// while the caller revalidates it in the background.
    StaleWhileRevalidate(Cached),
    /// Fresh partial response (`206`) starting at byte 0; the caller may
    /// complete it with `Range: bytes={from}-`.
    CompletePartial { cached: Cached, from: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PartialRange {
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) total: Option<u64>,
}

enum ByteRange {
    Exact(u64, u64),
    From(u64),
    Suffix(u64),
    Unsupported,
}

pub(crate) fn parse_content_range(headers: &HeaderMap) -> Option<PartialRange> {
    let raw = headers.get(header::CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = raw.strip_prefix("bytes ")?.trim();
    let (range, total_str) = rest.split_once('/')?;
    if range == "*" {
        return None;
    }
    let (start_s, end_s) = range.split_once('-')?;
    let start = start_s.parse::<u64>().ok()?;
    let end = end_s.parse::<u64>().ok()?;
    if start > end {
        return None;
    }
    let total = if total_str == "*" {
        None
    } else {
        let t = total_str.parse::<u64>().ok()?;
        if end >= t {
            return None;
        }
        Some(t)
    };
    Some(PartialRange { start, end, total })
}

fn parse_request_range(headers: &HeaderMap) -> Option<ByteRange> {
    let raw = headers.get(header::RANGE)?.to_str().ok()?.trim();
    let spec = raw.strip_prefix("bytes=")?.trim();
    if spec.contains(',') || spec.is_empty() {
        return Some(ByteRange::Unsupported);
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return Some(ByteRange::Unsupported);
    };
    if start_s.is_empty() {
        let Ok(n) = end_s.parse::<u64>() else { return Some(ByteRange::Unsupported) };
        if n == 0 {
            return Some(ByteRange::Unsupported);
        }
        Some(ByteRange::Suffix(n))
    } else if end_s.is_empty() {
        let Ok(s) = start_s.parse::<u64>() else { return Some(ByteRange::Unsupported) };
        Some(ByteRange::From(s))
    } else {
        let (Ok(s), Ok(e)) = (start_s.parse::<u64>(), end_s.parse::<u64>()) else {
            return Some(ByteRange::Unsupported);
        };
        if s > e {
            return Some(ByteRange::Unsupported);
        }
        Some(ByteRange::Exact(s, e))
    }
}

struct Entry {
    id: u64,
    lru_slot: u32,
    vary: Vec<(HeaderName, Option<String>)>,
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    partial: Option<PartialRange>,
    /// Wall-clock seconds (RFC 9111 §4.2.3 request_time / response_time).
    request_time: f64,
    response_time: f64,
    /// Precomputed RFC 9111 §4.2.3 corrected_initial_age, freshness lifetime,
    /// parsed response directives, and flags (recomputed on insert and 304).
    corrected_initial_age: f64,
    freshness_lifetime: f64,
    response_directives: Directives,
    response_no_cache: bool,
    has_validators: bool,
    mime_info: PrecomputedMime,
    protocol: Version,
    used: u64,
    size: usize,
    /// [`Cached::encoded_len`].
    encoded_len: u64,
    /// pyro: the request it answered carried credentials (cookies, HTTP authentication: a
    /// `credentials` mode of "include", or "same-origin" to its origin). A response is served
    /// only to a request of the same kind: a credentialed one never answers an anonymous CORS
    /// request (it may be personalized), nor the other way round (as Chromium keys it).
    credentialed: bool,
    /// The response's `No-Vary-Search` (never the default one) with the URL it answered: requests
    /// for URLs equivalent to it under that variance take this entry (`HttpCache::nvs_match`).
    nvs: Option<(NoVarySearch, Url)>,
    /// Fetch "HTTP cache partitions": the top-level site the request was made under (`None`: none
    /// known, which is a partition of its own). A response answers only requests of its partition.
    partition: Option<String>,
    /// The request carried `Authorization`: no heuristic lifetime (RFC 9111 §3.5 asks a shared
    /// cache for an explicit one; a private cache keeps to the same caution for credentialed content).
    authorized: bool,
}

impl Entry {
    fn compute_metadata(
        headers: &HeaderMap,
        request_time: f64,
        response_time: f64,
        shared: bool,
        authorized: bool,
    ) -> (f64, f64, Directives, bool, bool) {
        let date = header_date(headers, header::DATE).unwrap_or(response_time);
        let age_value = headers
            .get(header::AGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0) as f64;
        let apparent_age = (response_time - date).max(0.0);
        let response_delay = (response_time - request_time).max(0.0);
        let corrected_initial_age = apparent_age.max(age_value + response_delay);

        let d = Directives::parse(headers, false);
        let max_age = if shared && d.s_maxage.is_some() { d.s_maxage } else { d.max_age };
        let freshness_lifetime = match max_age {
            Some(Some(s)) => s as f64,
            Some(None) => 0.0,
            None => match headers.get(header::EXPIRES) {
                Some(v) => {
                    let expires = v.to_str().ok().and_then(parse_http_date);
                    expires.map_or(0.0, |e| (e - date).max(0.0))
                }
                None => {
                    if authorized {
                        0.0
                    } else if let Some(modified) = header_date(headers, header::LAST_MODIFIED) {
                        ((date - modified) * 0.1).clamp(0.0, 24.0 * 3600.0)
                    } else {
                        0.0
                    }
                }
            },
        };
        let response_no_cache = d.no_cache || (!d.immutable && pragma_no_cache(headers));
        let has_validators = headers.contains_key(header::ETAG) || headers.contains_key(header::LAST_MODIFIED);
        (corrected_initial_age, freshness_lifetime, d, response_no_cache, has_validators)
    }

    fn refresh_metadata(&mut self, shared: bool) {
        let (age, lifetime, d, no_cache, validators) =
            Self::compute_metadata(&self.headers, self.request_time, self.response_time, shared, self.authorized);
        self.corrected_initial_age = age;
        self.freshness_lifetime = lifetime;
        self.response_directives = d;
        self.response_no_cache = no_cache;
        self.has_validators = validators;
        self.mime_info = std::sync::Arc::new(crate::request::extract_mime_info(&self.headers));
    }

    #[inline]
    fn current_age(&self, now: f64) -> f64 {
        self.corrected_initial_age + (now - self.response_time).max(0.0)
    }

    /// Whether this entry answers a request of `request`'s kind (partition, credentials, `Vary`).
    /// (A private cache never has `None` here: [`HttpCache::lookup`] and `insert` refuse it.)
    #[inline]
    fn serves(&self, partition: Option<&str>, request: &HeaderMap, credentialed: bool) -> bool {
        self.credentialed == credentialed && self.partition.as_deref() == partition && self.matches(request)
    }

    #[inline]
    fn has_validators(&self) -> bool {
        self.has_validators
    }

    #[inline]
    fn matches(&self, request: &HeaderMap) -> bool {
        self.vary.is_empty()
            || self.vary.iter().all(|(name, expected)| header_value_matches(request, name, expected.as_deref()))
    }

    fn cached(&self, age: f64) -> Cached {
        let mut headers = self.headers.clone();
        headers.insert(header::AGE, HeaderValue::from(age.floor() as u64));
        Cached {
            id: self.id,
            status: self.status,
            headers,
            body: self.body.clone(),
            protocol: self.protocol,
            encoded_len: self.encoded_len,
            mime_info: Some(self.mime_info.clone()),
        }
    }

    fn slice_range(&self, age: f64, spec: &ByteRange) -> Option<Cached> {
        let len = self.body.len() as u64;
        if len == 0 {
            return None;
        }
        let (offset, slice_len, cr_start, cr_end, cr_total) = match self.partial {
            None => {
                if self.status != StatusCode::OK {
                    return None;
                }
                let (s, e) = match *spec {
                    ByteRange::Exact(s, e) => (s, e.min(len - 1)),
                    ByteRange::From(s) => (s, len - 1),
                    ByteRange::Suffix(n) => (len.saturating_sub(n), len - 1),
                    ByteRange::Unsupported => return None,
                };
                if s > e || s >= len {
                    return None;
                }
                (s as usize, (e - s + 1) as usize, s, e, Some(len))
            }
            Some(p) => {
                let stored_end = p.start + len;
                let reaches_eof = p.total.is_some_and(|t| p.end + 1 >= t);
                match *spec {
                    ByteRange::Exact(s, e) => {
                        if s < p.start || s >= stored_end {
                            return None;
                        }
                        if e >= stored_end && !reaches_eof {
                            return None;
                        }
                        let actual_e = e.min(stored_end - 1);
                        ((s - p.start) as usize, (actual_e - s + 1) as usize, s, actual_e, p.total)
                    }
                    ByteRange::From(s) => {
                        if !reaches_eof || s < p.start || s >= stored_end {
                            return None;
                        }
                        let actual_e = stored_end - 1;
                        ((s - p.start) as usize, (actual_e - s + 1) as usize, s, actual_e, p.total)
                    }
                    ByteRange::Suffix(n) => {
                        if !reaches_eof || len < n {
                            return None;
                        }
                        let offset = (len - n) as usize;
                        let total = p.total?;
                        let s = total.saturating_sub(n);
                        (offset, n as usize, s, total - 1, Some(total))
                    }
                    ByteRange::Unsupported => return None,
                }
            }
        };
        let mut cached = self.cached(age);
        cached.status = StatusCode::PARTIAL_CONTENT;
        cached.body = self.body.slice(offset..offset + slice_len);
        let total_str = cr_total.map_or_else(|| "*".to_owned(), |t| t.to_string());
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {cr_start}-{cr_end}/{total_str}")) {
            cached.headers.insert(header::CONTENT_RANGE, cr);
        }
        if let Ok(cl) = HeaderValue::from_str(&slice_len.to_string()) {
            cached.headers.insert(header::CONTENT_LENGTH, cl);
        }
        Some(cached)
    }
}

const LRU_NONE: u32 = u32::MAX;

struct LruNode {
    key: String,
    id: u64,
    prev: u32,
    next: u32,
}

#[derive(Default)]
struct LruList {
    nodes: Vec<LruNode>,
    free: Vec<u32>,
    head: u32, // MRU
    tail: u32, // LRU
}

impl LruList {
    fn new() -> Self {
        Self { nodes: Vec::new(), free: Vec::new(), head: LRU_NONE, tail: LRU_NONE }
    }

    fn clear(&mut self) {
        self.nodes.clear();
        self.free.clear();
        self.head = LRU_NONE;
        self.tail = LRU_NONE;
    }

    fn push_front(&mut self, key: String, id: u64) -> u32 {
        let slot = if let Some(s) = self.free.pop() {
            let n = &mut self.nodes[s as usize];
            n.key = key;
            n.id = id;
            n.prev = LRU_NONE;
            n.next = self.head;
            s
        } else {
            let s = self.nodes.len() as u32;
            self.nodes.push(LruNode { key, id, prev: LRU_NONE, next: self.head });
            s
        };
        if self.head != LRU_NONE {
            self.nodes[self.head as usize].prev = slot;
        } else {
            self.tail = slot;
        }
        self.head = slot;
        slot
    }

    #[inline]
    fn touch(&mut self, slot: u32) {
        if self.head == slot || slot == LRU_NONE {
            return;
        }
        let (prev, next) = {
            let n = &self.nodes[slot as usize];
            (n.prev, n.next)
        };
        if prev != LRU_NONE {
            self.nodes[prev as usize].next = next;
        }
        if next != LRU_NONE {
            self.nodes[next as usize].prev = prev;
        } else {
            self.tail = prev;
        }
        let old_head = self.head;
        self.nodes[slot as usize].prev = LRU_NONE;
        self.nodes[slot as usize].next = old_head;
        if old_head != LRU_NONE {
            self.nodes[old_head as usize].prev = slot;
        } else {
            self.tail = slot;
        }
        self.head = slot;
    }

    fn remove(&mut self, slot: u32) {
        if slot == LRU_NONE {
            return;
        }
        let (prev, next) = {
            let n = &mut self.nodes[slot as usize];
            n.key.clear();
            let p = n.prev;
            let nx = n.next;
            n.prev = LRU_NONE;
            n.next = LRU_NONE;
            (p, nx)
        };
        if prev != LRU_NONE {
            self.nodes[prev as usize].next = next;
        } else {
            self.head = next;
        }
        if next != LRU_NONE {
            self.nodes[next as usize].prev = prev;
        } else {
            self.tail = prev;
        }
        self.free.push(slot);
    }

    fn pop_back(&mut self) -> Option<(String, u64)> {
        let slot = self.tail;
        if slot == LRU_NONE {
            return None;
        }
        let prev = self.nodes[slot as usize].prev;
        let key = std::mem::take(&mut self.nodes[slot as usize].key);
        let id = self.nodes[slot as usize].id;
        self.nodes[slot as usize].prev = LRU_NONE;
        self.nodes[slot as usize].next = LRU_NONE;
        if prev != LRU_NONE {
            self.nodes[prev as usize].next = LRU_NONE;
            self.tail = prev;
        } else {
            self.head = LRU_NONE;
            self.tail = LRU_NONE;
        }
        self.free.push(slot);
        Some((key, id))
    }
}

pub(crate) struct HttpCache {
    /// Shared (cross-context) asset store: stricter storability, s-maxage.
    shared: bool,
    entries: FxHashMap<String, Vec<Entry>>,
    /// Entries that carry a `No-Vary-Search`: the keys they are stored under, by [`path_key`] (the
    /// URL without its query). Never read while it is empty, so a cache that stored none pays
    /// nothing; keys of evicted entries are skipped on use and dropped by `index_nvs`.
    nvs_index: FxHashMap<String, Vec<String>>,
    nvs_prune_at: usize,
    bytes: usize,
    max_bytes: usize,
    max_entry_bytes: usize,
    tick: u64,
    next_id: u64,
    lru: LruList,
}

impl HttpCache {
    pub fn new(max_bytes: usize, max_entry_bytes: usize) -> Self {
        HttpCache {
            shared: false,
            entries: FxHashMap::default(),
            nvs_index: FxHashMap::default(),
            nvs_prune_at: NVS_PRUNE_MIN,
            bytes: 0,
            max_bytes,
            max_entry_bytes: max_entry_bytes.min(max_bytes),
            tick: 0,
            next_id: 0,
            lru: LruList::new(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.max_bytes > 0
    }

    /// Largest body this cache will store.
    pub fn max_entry_bytes(&self) -> usize {
        self.max_entry_bytes
    }

    /// (entries, logical bytes).
    pub fn usage(&self) -> (usize, usize) {
        (self.entries.values().map(Vec::len).sum(), self.bytes)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.nvs_index.clear();
        self.lru.clear();
        self.bytes = 0;
    }

    /// Removes the responses of `url`'s origin (`Clear-Site-Data: "cache"`).
    /// Removes the responses of `url`'s origin in `partition` (`Clear-Site-Data: "cache"`
    /// partitioned by top-level site and ancestor cross-site bit).
    pub fn clear_origin_in_partition(&mut self, url: &Url, partition: Option<&str>) {
        let origin_prefix = format!("{}/", url.origin().ascii_serialization());
        let bytes = &mut self.bytes;
        let lru = &mut self.lru;
        self.entries.retain(|key, variants| {
            let matches_origin = key.starts_with(&origin_prefix) || key.len() == origin_prefix.len() - 1 && origin_prefix.starts_with(key.as_str());
            if matches_origin {
                let mut removed = 0usize;
                variants.retain(|e| {
                    let drop_it = e.partition.as_deref() == partition;
                    if drop_it {
                        removed += e.size;
                        lru.remove(e.lru_slot);
                    }
                    !drop_it
                });
                *bytes -= removed;
                !variants.is_empty()
            } else {
                true
            }
        });
        self.prune_nvs();
    }

    /// Removes the responses of every URL whose host is at `site` (a registrable domain as
    /// [`crate::cookies::site_of`] names it): Bounce Tracking Mitigations' "clear cache entries".
    pub fn clear_site(&mut self, site: &str) {
        let bytes = &mut self.bytes;
        let lru = &mut self.lru;
        self.entries.retain(|key, variants| {
            let at_site = Url::parse(key).ok().and_then(|k| k.host_str().map(|h| crate::cookies::site_of(&h.to_ascii_lowercase()).eq_ignore_ascii_case(site))).unwrap_or(false);
            if at_site {
                for e in variants.iter() {
                    *bytes -= e.size;
                    lru.remove(e.lru_slot);
                }
            }
            !at_site
        });
        self.prune_nvs();
    }

    /// Fast caller-thread lookup for a fresh, non-redirect, non-partial, non-Vary hit
    /// when `request` carries no `Cache-Control`, `Pragma`, or `Range` headers.
    /// Returns `None` for any miss, stale/revalidation, Vary, partial, or redirect case
    /// so the caller can fall back to the full I/O path.
    pub fn lookup_direct(
        &mut self,
        partition: Option<&str>,
        url: &Url,
        credentialed: bool,
        mode: CacheMode,
        now: f64,
    ) -> Option<Cached> {
        if matches!(mode, CacheMode::NoStore | CacheMode::Reload | CacheMode::NoCache)
            || !self.enabled()
            || self.entries.is_empty()
        {
            return None;
        }
        if partition.is_none() && !self.shared {
            return None;
        }
        let exact = key(url);
        let variants = self.entries.get_mut(exact)?;
        let entry = variants.iter_mut().find(|e| {
            e.credentialed == credentialed
                && e.partition.as_deref() == partition
                && e.vary.is_empty()
                && e.partial.is_none()
                && !e.status.is_redirection()
        })?;
        let age = entry.current_age(now);
        let fresh_enough = (entry.freshness_lifetime > age && !entry.response_no_cache)
            || matches!(mode, CacheMode::ForceCache | CacheMode::OnlyIfCached);
        if !fresh_enough {
            return None;
        }
        self.tick += 1;
        entry.used = self.tick;
        let slot = entry.lru_slot;
        let cached = entry.cached(age);
        self.lru.touch(slot);
        Some(cached)
    }

    /// `partition`: the top-level site of the request ([`Entry::partition`]). `credentialed`: the
    /// request carries credentials ([`Entry::credentialed`]).
    pub fn lookup(
        &mut self,
        partition: Option<&str>,
        url: &Url,
        request: &HeaderMap,
        credentialed: bool,
        mode: CacheMode,
        now: f64,
    ) -> Lookup {
        if matches!(mode, CacheMode::NoStore | CacheMode::Reload) || !self.enabled() {
            return Lookup::Miss;
        }
        // A private cache serves only a request whose partition is known. An unknown one (a
        // document of an opaque origin, one the loader could not find) must not share a bucket with
        // every other unknown one: either could probe what the other loaded. The shared asset store
        // keeps no partitions.
        if partition.is_none() && !self.shared {
            return Lookup::Miss;
        }
        if self.entries.is_empty() {
            return Lookup::Miss;
        }
        // Look up the candidate entry FIRST (1 FxHashMap probe) before parsing request
        // Cache-Control / Pragma / Range headers, so cache misses exit immediately.
        let exact = key(url);
        let mut by_nvs = false;
        let entry = match self.entries.get_mut(exact).and_then(|v| v.iter_mut().find(|e| e.serves(partition, request, credentialed))) {
            Some(entry) => entry,
            None => {
                let Some(nvs_key) = self.nvs_match(partition, url, request, credentialed) else {
                    return Lookup::Miss;
                };
                by_nvs = true;
                let Some(entry) = self.entries.get_mut(&nvs_key).and_then(|v| {
                    v.iter_mut().find(|e| {
                        e.serves(partition, request, credentialed)
                            && e.nvs.as_ref().is_some_and(|(nvs, stored)| nvs.equivalent(stored, url))
                    })
                }) else {
                    return Lookup::Miss;
                };
                entry
            }
        };
        let req = if request.contains_key(header::CACHE_CONTROL) || request.contains_key(header::PRAGMA) {
            Directives::parse(request, true)
        } else {
            Directives::default()
        };
        if req.no_store {
            return Lookup::Miss;
        }
        let req_range = if request.contains_key(header::RANGE) { parse_request_range(request) } else { None };
        if matches!(req_range, Some(ByteRange::Unsupported)) {
            return Lookup::Miss;
        }
        self.tick += 1;
        entry.used = self.tick;
        let lru_slot = entry.lru_slot;
        let age = entry.current_age(now);
        let lifetime = entry.freshness_lifetime;
        let outcome = {
            let redirect = entry.status.is_redirection();
            let response = &entry.response_directives;
            let response_no_cache = entry.response_no_cache;
            let request_allows_age = req.max_age.is_none_or(|m| m.is_some_and(|m| age <= m as f64));
            let fresh_enough = lifetime > age
                && !response_no_cache
                && !req.no_cache
                && mode != CacheMode::NoCache
                && request_allows_age
                && req.min_fresh.is_none_or(|m| lifetime - age >= m as f64);
            // RFC 9111 §5.2.1.2: a request that accepts staleness takes a stale entry (the private
            // cache only; never one that must be revalidated).
            let stale_accepted = !self.shared
                && lifetime <= age
                && !response_no_cache
                && !response.must_revalidate
                && !req.no_cache
                && mode != CacheMode::NoCache
                && request_allows_age
                && req.max_stale.is_some_and(|m| m.is_none_or(|m| age - lifetime <= m as f64));
            // RFC 5861 §3: a request that asks for nothing fresher than the
            // default takes a stale entry inside the window (the private cache).
            let stale_while_revalidate = !self.shared
                && mode == CacheMode::Default
                && !response_no_cache
                && !req.no_cache
                && req.max_age.is_none()
                && req.min_fresh.is_none()
                && !response.must_revalidate
                && response.stale_while_revalidate.is_some_and(|window| age < lifetime + window as f64);
            if fresh_enough || stale_accepted || matches!(mode, CacheMode::ForceCache | CacheMode::OnlyIfCached) {
                match (&req_range, entry.partial) {
                    (None, None) => Lookup::Hit(entry.cached(age)),
                    (None, Some(p)) if p.start == 0 && !entry.body.is_empty() => {
                        if matches!(mode, CacheMode::OnlyIfCached) || req.only_if_cached {
                            Lookup::Miss
                        } else if mode == CacheMode::ForceCache {
                            Lookup::Hit(entry.cached(age))
                        } else {
                            Lookup::CompletePartial { cached: entry.cached(age), from: entry.body.len() as u64 }
                        }
                    }
                    (None, Some(_)) => Lookup::Miss,
                    (Some(spec), _) => match entry.slice_range(age, spec) {
                        Some(sliced) => Lookup::Hit(sliced),
                        None => Lookup::Miss,
                    },
                }
            } else if redirect || entry.partial.is_some() || req_range.is_some() {
                // A 304 to a redirect, or stale partial/ranged responses, go to the network.
                Lookup::Miss
            } else if stale_while_revalidate {
                Lookup::StaleWhileRevalidate(entry.cached(age))
            } else if entry.has_validators() {
                Lookup::Revalidate(entry.cached(age))
            } else {
                Lookup::Miss
            }
        };
        if by_nvs && !matches!(outcome, Lookup::Hit(_)) {
            return Lookup::Miss;
        }
        self.lru.touch(lru_slot);
        outcome
    }

    /// The key of an entry for another URL that `url` is equivalent to under the `No-Vary-Search`
    /// of that entry's response, and which serves a request of this kind.
    fn nvs_match(&self, partition: Option<&str>, url: &Url, request: &HeaderMap, credentialed: bool) -> Option<String> {
        if self.nvs_index.is_empty() {
            return None;
        }
        self.nvs_index.get(path_key(url))?.iter().find(|k| {
            self.entries.get(k.as_str()).is_some_and(|variants| {
                variants.iter().any(|e| {
                    e.serves(partition, request, credentialed)
                        && e.nvs.as_ref().is_some_and(|(nvs, stored)| nvs.equivalent(stored, url))
                })
            })
        }).cloned()
    }

    /// Records that the entries under `k` (the key of `url`) carry a `No-Vary-Search`. A path
    /// keeps at most [`NVS_KEYS_PER_PATH`] keys, the oldest dropped; the keys of evicted entries
    /// are swept out once the index has doubled (and dropped at once when the key's last entry goes,
    /// `forget_key`).
    fn index_nvs(&mut self, url: &Url, k: &str) {
        let keys = self.nvs_index.entry(path_key(url).to_owned()).or_default();
        if !keys.iter().any(|x| x == k) {
            keys.push(k.to_owned());
            if keys.len() > NVS_KEYS_PER_PATH {
                keys.remove(0);
            }
        }
        if self.nvs_index.len() >= self.nvs_prune_at {
            self.prune_nvs();
            self.nvs_prune_at = (self.nvs_index.len() * 2).max(NVS_PRUNE_MIN);
        }
    }

    /// Drops the index keys that no longer name a stored entry.
    fn prune_nvs(&mut self) {
        let entries = &self.entries;
        self.nvs_index.retain(|_, keys| {
            keys.retain(|k| entries.contains_key(k.as_str()));
            !keys.is_empty()
        });
    }

    /// `k` is no longer a key of `entries`: its `nvs_index` mention goes too.
    fn forget_key(&mut self, k: &str) {
        if self.nvs_index.is_empty() {
            return;
        }
        let path = path_of(k);
        if let Some(keys) = self.nvs_index.get_mut(path) {
            keys.retain(|x| x != k);
            if keys.is_empty() {
                self.nvs_index.remove(path);
            }
        }
    }

    /// Whether a final response to `method` for `url` may be stored (RFC 9111 §3).
    pub fn storable_request(
        &self,
        method: &http::Method,
        url: &Url,
        status: StatusCode,
        response: &HeaderMap,
        request: &HeaderMap,
        mode: CacheMode,
    ) -> bool {
        if *method == http::Method::GET {
            return self.storable(status, response, request, mode);
        }
        if !matches!(*method, http::Method::POST | http::Method::PATCH) || self.shared {
            return false;
        }
        // RFC 9111 §3 / §4.4: responses to POST/PATCH may only be stored (for subsequent GET/HEAD)
        // when they include explicit freshness information AND a `Content-Location` that resolves
        // to the same URI as the effective request URI (ignoring fragments).
        let Some(cl_raw) = response.get(header::CONTENT_LOCATION).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let Ok(mut cl) = url.join(cl_raw.trim()) else {
            return false;
        };
        cl.set_fragment(None);
        let mut req_uri = url.clone();
        req_uri.set_fragment(None);
        if cl != req_uri {
            return false;
        }
        let resp = Directives::parse(response, false);
        let explicit = resp.max_age.is_some() || response.contains_key(header::EXPIRES);
        explicit && self.storable(status, response, request, mode)
    }

    /// Whether a final response may be stored (RFC 9111 §3, plus the scope above).
    pub fn storable(&self, status: StatusCode, response: &HeaderMap, request: &HeaderMap, mode: CacheMode) -> bool {
        if !self.enabled() || mode == CacheMode::NoStore {
            return false;
        }
        if self.shared {
            return shared_storable(status, response, request);
        }
        // RFC 9111 §3: any final status the cache understands, partial content
        // (`Range` is unsupported) aside; a redirect only with a `Location` it
        // can be followed to (and, below, an explicit lifetime).
        let followable = matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) && response.contains_key(header::LOCATION);
        let partial_ok = !self.shared && status == StatusCode::PARTIAL_CONTENT && parse_content_range(response).is_some();
        if status.is_informational()
            || (status.is_redirection() && !followable)
            || (status == StatusCode::PARTIAL_CONTENT && !partial_ok)
            || !(200..600).contains(&status.as_u16())
        {
            return false;
        }
        let (req, resp) = (Directives::parse(request, true), Directives::parse(response, false));
        if req.no_store || resp.no_store {
            return false;
        }
        if response.contains_key(header::SET_COOKIE)
            || (status != StatusCode::PARTIAL_CONTENT && response.contains_key(header::CONTENT_RANGE))
        {
            return false;
        }
        if vary_names(response).is_none() {
            return false; // Vary: *
        }
        let explicit = resp.max_age.is_some() || response.contains_key(header::EXPIRES);
        // Without an explicit lifetime an entry is kept to be served for its heuristic lifetime
        // (RFC 9111 §4.2.2: `Last-Modified`) or revalidated, for the statuses that are cacheable by
        // default (RFC 9110 §15.1) and for the other 2xx of a `public` response (RFC 9111 §3). A
        // redirect is stored only with an explicit lifetime.
        // `public` extends it to the other 2xx only (WPT heuristic: a `299` with `public`); never to
        // a 4xx or 5xx, which would be served for up to a day on a tenth of a `Last-Modified`.
        let heuristic = matches!(status.as_u16(), 200 | 203 | 204 | 404 | 405 | 410 | 414 | 501)
            || (resp.public && status.is_success());
        explicit
            || (heuristic
                && !status.is_redirection()
                && (response.contains_key(header::ETAG) || response.contains_key(header::LAST_MODIFIED)))
    }

    /// Stores a complete response. `request` is the header map actually sent,
    /// so that `Vary` is matched against what the server saw.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        partition: Option<&str>,
        url: &Url,
        request: &HeaderMap,
        credentialed: bool,
        status: StatusCode,
        response: &HeaderMap,
        body: Bytes,
        request_time: f64,
        response_time: f64,
        protocol: Version,
        encoded_len: u64,
    ) {
        let Some(names) = vary_names(response) else { return };
        if body.len() > self.max_entry_bytes || (partition.is_none() && !self.shared) {
            return;
        }
        let vary: Vec<_> = names.into_iter().map(|n| (n.clone(), header_value(request, &n))).collect();
        let headers = storable_headers(response);
        let k = key(url);
        let size = body.len() + header_bytes(&headers) + k.len() + ENTRY_OVERHEAD;
        if size > self.max_bytes {
            return;
        }
        self.tick += 1;
        self.next_id += 1;
        let id = self.next_id;
        let used = self.tick;
        let nvs = NoVarySearch::from_headers(response);
        let nvs = (!nvs.is_default()).then(|| (nvs, url.clone()));
        let partial = (status == StatusCode::PARTIAL_CONTENT)
            .then(|| parse_content_range(response))
            .flatten();
        let authorized = request.contains_key(header::AUTHORIZATION);
        let (corrected_initial_age, freshness_lifetime, response_directives, response_no_cache, has_validators) =
            Entry::compute_metadata(&headers, request_time, response_time, self.shared, authorized);
        let mime_info = std::sync::Arc::new(crate::request::extract_mime_info(&headers));
        let lru_slot = self.lru.push_front(k.to_owned(), id);
        let entry = Entry {
            id,
            lru_slot,
            vary,
            status,
            headers,
            body,
            partial,
            request_time,
            response_time,
            corrected_initial_age,
            freshness_lifetime,
            response_directives,
            response_no_cache,
            has_validators,
            mime_info,
            protocol,
            used,
            size,
            encoded_len,
            credentialed,
            nvs,
            partition: partition.map(str::to_owned),
            authorized,
        };
        let variants = self.entries.entry(k.to_owned()).or_default();
        if let Some(i) = variants
            .iter()
            .position(|e| {
                e.vary == entry.vary
                    && e.credentialed == credentialed
                    && e.partition == entry.partition
                    && (entry.partial.is_none() || e.partial == entry.partial)
            })
        {
            let removed = variants.remove(i);
            self.bytes -= removed.size;
            self.lru.remove(removed.lru_slot);
        }
        // The variants one partition keeps are capped, not the ones the URL has in all: another
        // site's inserts must not evict this one's (a side channel, and a way to flush them).
        if variants.iter().filter(|e| e.partition == entry.partition).count() >= MAX_VARIANTS {
            let lru_idx = variants
                .iter()
                .enumerate()
                .filter(|(_, e)| e.partition == entry.partition)
                .min_by_key(|(_, e)| e.used)
                .map(|(i, _)| i)
                .unwrap();
            let removed = variants.remove(lru_idx);
            self.bytes -= removed.size;
            self.lru.remove(removed.lru_slot);
        }
        self.bytes += entry.size;
        let indexed = entry.nvs.is_some();
        variants.push(entry);
        if indexed {
            self.index_nvs(url, k);
        }
        self.evict();
    }

    /// Applies a 304 to the entry it revalidated (RFC 9111 §4.3.4). Returns
    /// the updated response, or `None` if it no longer matches: the entry is
    /// gone, a strong ETag differs, or it is of the other kind than the request the 304 answered
    /// (pyro: `credentialed`, as that request was last sent: an authenticated retry's 304 never
    /// merges into an anonymous entry). The caller must then fetch unconditionally.
    pub fn update_from_304(
        &mut self,
        url: &Url,
        id: u64,
        not_modified: &HeaderMap,
        request_time: f64,
        response_time: f64,
        credentialed: bool,
    ) -> Option<Cached> {
        let k = key(url);
        let variants = self.entries.get_mut(k)?;
        let i = variants.iter().position(|e| e.id == id && e.credentialed == credentialed)?;
        let stored_etag = variants[i].headers.get(header::ETAG).cloned();
        if let (Some(new), Some(old)) = (not_modified.get(header::ETAG), stored_etag.as_ref()) {
            if new != old {
                let removed = variants.remove(i);
                self.bytes -= removed.size;
                self.lru.remove(removed.lru_slot);
                if variants.is_empty() {
                    self.entries.remove(k);
                    self.forget_key(k);
                }
                return None;
            }
        }
        let shared = self.shared;
        let entry = &mut variants[i];
        for name in not_modified.keys() {
            if is_hop_by_hop(name) || name == header::CONTENT_LENGTH || name == header::CONTENT_ENCODING {
                continue;
            }
            entry.headers.remove(name);
            for v in not_modified.get_all(name) {
                entry.headers.append(name.clone(), v.clone());
            }
        }
        entry.request_time = request_time;
        entry.response_time = response_time;
        entry.refresh_metadata(shared);
        self.tick += 1;
        entry.used = self.tick;
        let lru_slot = entry.lru_slot;
        let old = entry.size;
        entry.size = entry.body.len() + header_bytes(&entry.headers) + k.len() + ENTRY_OVERHEAD;
        let age = entry.current_age(response_time);
        let cached = entry.cached(age);
        self.bytes = self.bytes - old + entry.size;
        self.lru.touch(lru_slot);
        self.evict();
        Some(cached)
    }

    /// Drops every stored response for `url` in `partition` (RFC 9111 §4.4: the partition the
    /// unsafe request was made under; other sites' copies are not this request's to invalidate),
    /// and those stored under another URL that `No-Vary-Search` makes equivalent to it (they answer
    /// requests for `url` too, so they are as stale).
    pub fn invalidate(&mut self, partition: Option<&str>, url: &Url) {
        let k = key(url);
        self.invalidate_key(partition, k, |_| true);
        if self.nvs_index.is_empty() {
            return;
        }
        let others: Vec<String> = self.nvs_index.get(path_key(url)).cloned().unwrap_or_default();
        for other in others.iter().filter(|o| o.as_str() != k) {
            self.invalidate_key(partition, other, |e| e.nvs.as_ref().is_some_and(|(nvs, stored)| nvs.equivalent(stored, url)));
        }
    }

    /// Removes the entries under `k` in `partition` that `which` selects; the key too when none is left.
    fn invalidate_key(&mut self, partition: Option<&str>, k: &str, which: impl Fn(&Entry) -> bool) {
        let Some(variants) = self.entries.get_mut(k) else { return };
        let mut freed = 0;
        let lru = &mut self.lru;
        variants.retain(|e| {
            let drop = e.partition.as_deref() == partition && which(e);
            if drop {
                freed += e.size;
                lru.remove(e.lru_slot);
            }
            !drop
        });
        self.bytes -= freed;
        if variants.is_empty() {
            self.entries.remove(k);
            self.forget_key(k);
        }
    }

    fn evict(&mut self) {
        while self.bytes > self.max_bytes {
            let Some((k, id)) = self.lru.pop_back() else { break };
            let Some(variants) = self.entries.get_mut(&k) else { continue };
            let Some(i) = variants.iter().position(|e| e.id == id) else { continue };
            self.bytes -= variants.remove(i).size;
            if variants.is_empty() {
                self.entries.remove(&k);
                self.forget_key(&k);
            }
        }
    }
}

/// Requests that may use or fill the shared asset cache: no credential-bearing
/// headers, so nothing personalized can be keyed or served by URL alone.
pub(crate) fn shared_request_eligible(request: &HeaderMap) -> bool {
    ![header::AUTHORIZATION, header::PROXY_AUTHORIZATION, header::COOKIE].iter().any(|h| request.contains_key(h))
}

/// Shared asset storability: a 200 explicitly marked `public` with an explicit
/// positive lifetime (`s-maxage` or `max-age`). Never `private`, `no-store` or
/// `no-cache`; no `Set-Cookie`; no `Vary` (one representation per URL); no
/// `Content-Range`. The request must carry no credential-bearing headers.
fn shared_storable(status: StatusCode, response: &HeaderMap, request: &HeaderMap) -> bool {
    if status != StatusCode::OK || !shared_request_eligible(request) {
        return false;
    }
    let (req, resp) = (Directives::parse(request, true), Directives::parse(response, false));
    if req.no_store || !resp.public || resp.private || resp.no_store || resp.no_cache {
        return false;
    }
    let lifetime = match (resp.s_maxage, resp.max_age) {
        (Some(s), _) => s,
        (None, m) => m.flatten(),
    };
    lifetime.is_some_and(|l| l > 0)
        && !response.contains_key(header::SET_COOKIE)
        && !response.contains_key(header::VARY)
        && !response.contains_key(header::CONTENT_RANGE)
}

/// Opt-in, process-wide shared cache used by every `NetClient` (browser context)
/// configured with the same handle; off unless explicitly enabled.
///
/// The contract is header- and credential-based, not MIME-, path- or
/// destination-based. ANY response is shared across those contexts when it is a
/// GET 200 explicitly marked `public` with a positive `s-maxage`/`max-age`; is
/// not `private`/`no-store`/`no-cache`; has no `Set-Cookie`, `Vary` or
/// `Content-Range`; and the request carried no `Authorization`,
/// `Proxy-Authorization` or `Cookie` ([`shared_storable`],
/// [`shared_request_eligible`]). Only fresh entries are served; there is no
/// revalidation.
/// - Never shared: cookie jars, credentialed or non-`public` responses, and
///   page state. pyro-browser gives no handle to a context with a proxy or
///   user agent of its own: what it loads goes out through its identity.
/// - A server that marks a response `public` and long-lived is trusted to mean
///   it for every client of that origin, as with any shared HTTP cache.
/// - In the TOS workload that motivated it, only content-hashed `/assets/` files
///   qualify. Its documents and API responses carry no such headers and are
///   requested with credentials. That is an observation about that workload,
///   not a guarantee for other sites.
#[derive(Clone)]
pub struct SharedAssetCache(std::sync::Arc<std::sync::Mutex<HttpCache>>);

impl std::fmt::Debug for SharedAssetCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (entries, bytes) = self.usage();
        f.debug_struct("SharedAssetCache").field("entries", &entries).field("bytes", &bytes).finish()
    }
}

/// Environment opt-in: whole MiB for the process-wide shared asset cache.
pub const SHARED_ASSET_CACHE_ENV: &str = "PYRO_SHARED_ASSET_CACHE_MB";

impl SharedAssetCache {
    pub fn new(max_bytes: usize, max_entry_bytes: usize) -> Self {
        let mut cache = HttpCache::new(max_bytes, max_entry_bytes);
        cache.shared = true;
        SharedAssetCache(std::sync::Arc::new(std::sync::Mutex::new(cache)))
    }

    /// The process-wide instance when `PYRO_SHARED_ASSET_CACHE_MB` is
    /// a positive integer (read once; the first size wins), else `None`.
    pub fn from_env() -> Option<Self> {
        static GLOBAL: std::sync::OnceLock<Option<SharedAssetCache>> = std::sync::OnceLock::new();
        GLOBAL
            .get_or_init(|| {
                let mb = std::env::var(SHARED_ASSET_CACHE_ENV).ok()?.trim().parse::<usize>().ok()?;
                (mb > 0).then(|| SharedAssetCache::new(mb * 1024 * 1024, (mb * 1024 * 1024).min(16 * 1024 * 1024)))
            })
            .clone()
    }

    /// (entries, logical bytes).
    pub fn usage(&self) -> (usize, usize) {
        self.0.lock().unwrap().usage()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut HttpCache) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }
}

/// The URL without its fragment, as serialized: `#` is percent-encoded
/// everywhere else in a serialized URL, so the text up to the first one is
/// what `set_fragment(None)` would leave, without the copy.
fn key(url: &Url) -> &str {
    let s = url.as_str();
    &s[..s.find('#').unwrap_or(s.len())]
}

/// The URL up to its query or fragment: what `No-Vary-Search` equivalence leaves unchanged
/// (`NoVarySearch::equivalent` compares scheme, credentials, host, port and path).
fn path_key(url: &Url) -> &str {
    path_of(url.as_str())
}

/// [`path_key`] of a serialized URL (an entry key).
fn path_of(s: &str) -> &str {
    &s[..s.find(|c: char| c == '?' || c == '#').unwrap_or(s.len())]
}

/// A response's `Pragma: no-cache`.
fn pragma_no_cache(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::PRAGMA)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|p| p.trim().eq_ignore_ascii_case("no-cache"))
}

/// `Vary` field names, `None` for `Vary: *`. `Accept-Encoding` and
/// `Available-Dictionary` do not count: entries keep decoded bodies, the
/// same whatever coding carried them, and a dictionary registered by a
/// response would otherwise keep that very response from being reused (as
/// Chromium, WPT fetch/compression-dictionary's registration test).
fn vary_names(headers: &HeaderMap) -> Option<Vec<HeaderName>> {
    let mut out = Vec::new();
    for v in headers.get_all(header::VARY) {
        for name in v.to_str().unwrap_or("*").split(',').map(str::trim).filter(|n| !n.is_empty()) {
            if name == "*" {
                return None;
            }
            if name.eq_ignore_ascii_case("accept-encoding") || name.eq_ignore_ascii_case("available-dictionary") {
                continue;
            }
            if let Ok(n) = HeaderName::from_bytes(name.as_bytes()) {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
    }
    Some(out)
}

/// A request header's combined value, whitespace-normalized for Vary matching.
fn header_value(headers: &HeaderMap, name: &HeaderName) -> Option<String> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    let mut out = String::with_capacity(first.len());
    let mut push_val = |v: &HeaderValue, first_line: bool| {
        if !first_line {
            out.push(',');
        }
        let s = String::from_utf8_lossy(v.as_bytes());
        for (i, part) in s.split(',').enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(part.trim());
        }
    };
    push_val(first, true);
    for v in values {
        push_val(v, false);
    }
    Some(out)
}

/// Zero-allocation Vary match: checks whether the normalized request header value for `name`
/// equals `expected` (which was produced by `header_value`).
fn header_value_matches(headers: &HeaderMap, name: &HeaderName, expected: Option<&str>) -> bool {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return expected.is_none();
    };
    let Some(mut rem) = expected else {
        return false;
    };
    let next_val = values.next();
    // Fast path: single ASCII header value (99.9% of requests).
    if next_val.is_none() {
        if let Ok(s) = first.to_str() {
            if !s.contains(',') {
                return s.trim() == rem;
            }
            let mut parts = s.split(',');
            if let Some(p0) = parts.next() {
                let p0 = p0.trim();
                let Some(rest) = rem.strip_prefix(p0) else { return false };
                rem = rest;
                for p in parts {
                    let Some(rest) = rem.strip_prefix(',') else { return false };
                    let p = p.trim();
                    let Some(rest) = rest.strip_prefix(p) else { return false };
                    rem = rest;
                }
                return rem.is_empty();
            }
        }
    }
    // Multi-line or non-UTF8 fallback.
    header_value(headers, name).as_deref() == Some(rem)
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// RFC 9111 §3.1: do not store connection-specific fields.
fn storable_headers(headers: &HeaderMap) -> HeaderMap {
    let connection: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()))
        .collect();
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if !is_hop_by_hop(name) && !connection.iter().any(|c| c == name.as_str()) {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

fn header_bytes(headers: &HeaderMap) -> usize {
    headers.iter().map(|(n, v)| n.as_str().len() + v.len() + 32).sum()
}

fn header_date(headers: &HeaderMap, name: HeaderName) -> Option<f64> {
    headers.get(name).and_then(|v| v.to_str().ok()).and_then(parse_http_date)
}

/// HTTP-date (RFC 9110 §5.6.7): IMF-fixdate, plus the obsolete RFC 850 and
/// asctime forms recipients must accept. Returns Unix seconds.
pub fn parse_http_date(s: &str) -> Option<f64> {
    let s = s.trim();
    let month = |m: &str| {
        ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"]
            .iter()
            .position(|x| x.eq_ignore_ascii_case(m))
            .map(|i| i as u32 + 1)
    };
    let hms = |t: &str| -> Option<(u32, u32, u32)> {
        let mut it = t.split(':').map(|x| x.parse::<u32>().ok());
        let (h, m, s) = (it.next()??, it.next()??, it.next()??);
        (it.next().is_none() && h < 24 && m < 60 && s < 61).then_some((h, m, s))
    };
    fn collect_up_to_5(text: &str) -> ([&str; 5], usize) {
        let mut arr = [""; 5];
        let mut n = 0usize;
        for tok in text.split_whitespace() {
            if n < 5 {
                arr[n] = tok;
            }
            n += 1;
        }
        (arr, n)
    }
    let (y, mo, d, (h, mi, se)) = if let Some((_, rest)) = s.split_once(", ") {
        let (p, len) = collect_up_to_5(rest);
        if len == 5 && p[4] == "GMT" {
            // IMF-fixdate: Sun, 06 Nov 1994 08:49:37 GMT
            (p[2].parse::<i64>().ok()?, month(p[1])?, p[0].parse::<u32>().ok()?, hms(p[3])?)
        } else if len == 3 && p[2] == "GMT" {
            // RFC 850: Sunday, 06-Nov-94 08:49:37 GMT. A two-digit year more than
            // 50 years in the future means the most recent past year with those
            // digits (RFC 9110 §5.6.7).
            let mut dmy_it = p[0].split('-');
            let (d0, d1, d2) = (dmy_it.next()?, dmy_it.next()?, dmy_it.next()?);
            if dmy_it.next().is_some() {
                return None;
            }
            let yy = d2.parse::<i64>().ok()?;
            let y = if d2.len() == 2 {
                let now = (crate::cookies::now_secs() / 86400.0 / 365.2425) as i64 + 1970;
                let candidate = now - now.rem_euclid(100) + yy;
                if candidate > now + 50 {
                    candidate - 100
                } else {
                    candidate
                }
            } else {
                yy
            };
            (y, month(d1)?, d0.parse::<u32>().ok()?, hms(p[1])?)
        } else {
            return None;
        }
    } else {
        // asctime: Sun Nov  6 08:49:37 1994
        let (p, len) = collect_up_to_5(s);
        if len != 5 {
            return None;
        }
        (p[4].parse::<i64>().ok()?, month(p[1])?, p[2].parse::<u32>().ok()?, hms(p[3])?)
    };
    if !(1..=31).contains(&d) {
        return None;
    }
    Some((days_from_civil(y, mo, d) * 86400 + (h * 3600 + mi * 60 + se) as i64) as f64)
}

/// Days since 1970-01-01 (Howard Hinnant's civil-from-days inverse).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(*k, v.parse().unwrap());
        }
        m
    }
    fn url(p: &str) -> Url {
        Url::parse(&format!("http://a.test{p}")).unwrap()
    }
    /// The partition the tests' requests are made under.
    const P: Option<&str> = Some("http://a.test");
    const T0: f64 = 784111777.0; // Sun, 06 Nov 1994 08:49:37 GMT

    #[test]
    fn http_dates_in_all_three_forms() {
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"), Some(T0));
        assert_eq!(parse_http_date("Sunday, 06-Nov-94 08:49:37 GMT"), Some(T0));
        assert_eq!(parse_http_date("Sun Nov  6 08:49:37 1994"), Some(T0));
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0.0));
        assert_eq!(parse_http_date("Wed, 29 Feb 2024 12:00:00 GMT"), Some(1709208000.0));
        for bad in ["0", "", "Sun, 06 Nov 1994 25:00:00 GMT", "Sun, 06 Foo 1994 08:49:37 GMT", "-1"] {
            assert_eq!(parse_http_date(bad), None, "{bad}");
        }
    }

    #[test]
    fn directives_parse_requests_and_responses() {
        let d = Directives::parse(
            &h(&[("cache-control", "No-Store, max-age=\"60\""), ("cache-control", "min-fresh=5")]),
            true,
        );
        assert_eq!((d.no_store, d.max_age, d.min_fresh), (true, Some(Some(60)), Some(5)));
        assert_eq!(Directives::parse(&h(&[("cache-control", "max-age=1, max-age=2")]), false).max_age, Some(None));
        assert_eq!(Directives::parse(&h(&[("cache-control", "max-age=abc")]), false).max_age, Some(None));
        assert!(Directives::parse(&h(&[("pragma", "no-cache")]), true).no_cache);
        assert!(!Directives::parse(&h(&[("pragma", "no-cache"), ("cache-control", "max-age=5")]), true).no_cache);
        assert!(!Directives::parse(&h(&[("pragma", "no-cache")]), false).no_cache, "Pragma is request-only");
        assert!(Directives::parse(&h(&[("cache-control", "no-cache=\"set-cookie\"")]), false).no_cache);
    }

    /// A 304 merges only into an entry of the same kind as the request it answered: an
    /// authenticated retry's 304 (credentialed) never refreshes the anonymous entry its first
    /// attempt revalidated, which stays as it was; the caller fetches in full (security review
    /// cycles 2-3, 2c).
    #[test]
    fn a_credentialed_304_never_merges_into_an_anonymous_entry() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let req = HeaderMap::new();
        let stale = h(&[("etag", "\"v1\""), ("cache-control", "max-age=0"), ("x-old", "1")]);
        c.insert(P, &url("/a"), &req, false, StatusCode::OK, &stale, Bytes::from_static(b"anon"), T0, T0, Version::HTTP_11, 0);
        let Lookup::Revalidate(stale) = c.lookup(P, &url("/a"), &req, false, CacheMode::Default, T0 + 10.0) else { panic!("stale") };
        let not_modified = h(&[("etag", "\"v1\""), ("cache-control", "max-age=600"), ("x-auth", "secret")]);
        assert!(c.update_from_304(&url("/a"), stale.id, &not_modified, T0 + 10.0, T0 + 10.0, true).is_none());
        let Lookup::Revalidate(again) = c.lookup(P, &url("/a"), &req, false, CacheMode::Default, T0 + 11.0) else {
            panic!("the anonymous entry is still stale (not refreshed by the credentialed 304)")
        };
        assert!(again.headers.get("x-auth").is_none());
        assert!(c.update_from_304(&url("/a"), stale.id, &not_modified, T0 + 12.0, T0 + 12.0, false).is_some());
    }

    /// A response to a credentialed request is never served to an anonymous one (a CORS request
    /// with credentials "same-origin" to another origin), nor the other way round: the cache
    /// matched URL and Vary only, so a personalized response reached an anonymous CORS request
    /// whose CORS check then passed on `Access-Control-Allow-Origin: *`.
    #[test]
    fn credentialed_and_anonymous_requests_are_served_apart() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let req = HeaderMap::new();
        let fresh = h(&[("cache-control", "max-age=100"), ("access-control-allow-origin", "*")]);
        c.insert(P, &url("/me"), &req, true, StatusCode::OK, &fresh, Bytes::from_static(b"alice"), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/me"), &req, false, CacheMode::Default, T0), Lookup::Miss));
        assert!(matches!(c.lookup(P, &url("/me"), &req, true, CacheMode::Default, T0), Lookup::Hit(_)));
        c.insert(P, &url("/me"), &req, false, StatusCode::OK, &fresh, Bytes::from_static(b"anon"), T0, T0, Version::HTTP_11, 0);
        let Lookup::Hit(anon) = c.lookup(P, &url("/me"), &req, false, CacheMode::Default, T0) else { panic!() };
        let Lookup::Hit(cred) = c.lookup(P, &url("/me"), &req, true, CacheMode::Default, T0) else { panic!() };
        assert_eq!((&anon.body[..], &cred.body[..]), (&b"anon"[..], &b"alice"[..]), "both kept, each for its own kind");
    }

    #[test]
    fn stale_while_revalidate_window() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let req = HeaderMap::new();
        let insert = |c: &mut HttpCache, path: &str, cc: &str| {
            c.insert(
                P,
                &url(path),
                &req,
                false,
                StatusCode::OK,
                &h(&[("cache-control", cc)]),
                Bytes::from_static(b"x"),
                T0,
                T0,
                Version::HTTP_11, 0,
            )
        };
        insert(&mut c, "/swr", "max-age=10, stale-while-revalidate=60");
        let lookup = |c: &mut HttpCache, path: &str, req: &HeaderMap, mode: CacheMode, t: f64| {
            c.lookup(P, &url(path), req, false, mode, t)
        };
        assert!(matches!(lookup(&mut c, "/swr", &req, CacheMode::Default, T0 + 5.0), Lookup::Hit(_)), "fresh");
        assert!(matches!(lookup(&mut c, "/swr", &req, CacheMode::Default, T0 + 30.0), Lookup::StaleWhileRevalidate(_)));
        assert!(matches!(lookup(&mut c, "/swr", &req, CacheMode::Default, T0 + 75.0), Lookup::Miss), "past the window");
        // A request that asks for something fresher, or another cache mode, does not take it.
        let no_cache = h(&[("cache-control", "no-cache")]);
        assert!(matches!(lookup(&mut c, "/swr", &no_cache, CacheMode::Default, T0 + 30.0), Lookup::Miss));
        assert!(matches!(lookup(&mut c, "/swr", &req, CacheMode::NoCache, T0 + 30.0), Lookup::Miss));
        // must-revalidate (RFC 9111 §5.2.2.2) and response no-cache keep it out of the window.
        insert(&mut c, "/must", "max-age=10, stale-while-revalidate=60, must-revalidate");
        assert!(matches!(lookup(&mut c, "/must", &req, CacheMode::Default, T0 + 30.0), Lookup::Miss));
        insert(&mut c, "/nc", "max-age=10, stale-while-revalidate=60, no-cache");
        assert!(matches!(lookup(&mut c, "/nc", &req, CacheMode::Default, T0 + 30.0), Lookup::Miss));
    }

    #[test]
    fn freshness_and_age_follow_rfc9111() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        let req = HeaderMap::new();
        // max-age=100, Age: 10, received 2 s after Date, 1 s response delay.
        c.insert(
            P,
            &url("/a"),
            &req,
            true,
            StatusCode::OK,
            &h(&[("cache-control", "max-age=100"), ("date", date), ("age", "10")]),
            Bytes::from_static(b"x"),
            T0 + 1.0,
            T0 + 2.0,
            Version::HTTP_11, 0,
        );
        // corrected initial age = max(2, 10 + 1) = 11; at T0 + 2 + 88 the age is 99 < 100: fresh.
        assert!(
            matches!(c.lookup(P, &url("/a"), &req, true, CacheMode::Default, T0 + 90.0), Lookup::Hit(ref x) if x.headers[header::AGE] == "99")
        );
        // At age 101 it is stale, and without validators it is a miss.
        assert!(matches!(c.lookup(P, &url("/a"), &req, true, CacheMode::Default, T0 + 92.0), Lookup::Miss));
        // Expires - Date gives the lifetime when there is no max-age; an invalid Expires is stale.
        c.insert(
            P,
            &url("/e"),
            &req,
            true,
            StatusCode::OK,
            &h(&[("date", date), ("expires", "Sun, 06 Nov 1994 08:50:37 GMT"), ("etag", "\"1\"")]),
            Bytes::new(),
            T0,
            T0,
            Version::HTTP_11, 0,
        );
        assert!(matches!(c.lookup(P, &url("/e"), &req, true, CacheMode::Default, T0 + 59.0), Lookup::Hit(_)));
        assert!(matches!(c.lookup(P, &url("/e"), &req, true, CacheMode::Default, T0 + 61.0), Lookup::Revalidate(_)));
        c.insert(
            P,
            &url("/z"),
            &req,
            true,
            StatusCode::OK,
            &h(&[("date", date), ("expires", "0"), ("etag", "\"1\"")]),
            Bytes::new(),
            T0,
            T0,
            Version::HTTP_11, 0,
        );
        assert!(matches!(c.lookup(P, &url("/z"), &req, true, CacheMode::Default, T0), Lookup::Revalidate(_)));
        // Request max-age / min-fresh constrain a fresh entry.
        let r = h(&[("cache-control", "max-age=50")]);
        assert!(matches!(c.lookup(P, &url("/a"), &r, true, CacheMode::Default, T0 + 60.0), Lookup::Miss));
        let r = h(&[("cache-control", "min-fresh=30")]);
        assert!(matches!(c.lookup(P, &url("/e"), &r, true, CacheMode::Default, T0 + 40.0), Lookup::Revalidate(_)));
        // force-cache / only-if-cached use stale entries.
        assert!(matches!(c.lookup(P, &url("/a"), &req, true, CacheMode::ForceCache, T0 + 1000.0), Lookup::Hit(_)));
    }

    #[test]
    fn storability_rules() {
        let c = HttpCache::new(1 << 20, 1 << 20);
        let none = HeaderMap::new();
        let ok = |resp: &[(&'static str, &str)]| c.storable(StatusCode::OK, &h(resp), &none, CacheMode::Default);
        assert!(ok(&[("cache-control", "max-age=60")]));
        assert!(ok(&[("etag", "\"v\"")]), "validators allow storing for revalidation");
        assert!(ok(&[("cache-control", "private, max-age=60")]), "private cache");
        assert!(!ok(&[]), "no heuristic freshness");
        assert!(!ok(&[("cache-control", "no-store, max-age=60")]));
        assert!(!ok(&[("cache-control", "max-age=60"), ("vary", "*")]));
        assert!(!ok(&[("cache-control", "max-age=60"), ("set-cookie", "a=b")]));
        assert!(!c.storable(
            StatusCode::PARTIAL_CONTENT,
            &h(&[("cache-control", "max-age=60")]),
            &none,
            CacheMode::Default
        ));
        assert!(!c.storable(
            StatusCode::MOVED_PERMANENTLY,
            &h(&[("cache-control", "max-age=60")]),
            &none,
            CacheMode::Default
        ));
        assert!(!c.storable(
            StatusCode::OK,
            &h(&[("cache-control", "max-age=60")]),
            &h(&[("cache-control", "no-store")]),
            CacheMode::Default
        ));
        assert!(!c.storable(StatusCode::OK, &h(&[("cache-control", "max-age=60")]), &none, CacheMode::NoStore));
        let status = |code: u16, resp: &[(&'static str, &str)]| {
            c.storable(StatusCode::from_u16(code).unwrap(), &h(resp), &none, CacheMode::Default)
        };
        assert!(status(500, &[("cache-control", "max-age=60")]), "any final status with an explicit lifetime");
        assert!(status(299, &[("expires", "Thu, 01 Dec 2094 16:00:00 GMT")]));
        assert!(!status(500, &[("etag", "\"v\"")]), "not heuristically cacheable: nothing to revalidate");
        assert!(!status(304, &[("cache-control", "max-age=60")]));
        assert!(status(302, &[("location", "/b"), ("expires", "Thu, 01 Dec 2094 16:00:00 GMT")]), "a followable redirect");
        assert!(!status(302, &[("location", "/b"), ("etag", "\"v\"")]), "a redirect is never revalidated");
        assert!(!status(300, &[("location", "/b"), ("cache-control", "max-age=60")]));
        assert!(!HttpCache::new(0, 0).storable(
            StatusCode::OK,
            &h(&[("cache-control", "max-age=60")]),
            &none,
            CacheMode::Default
        ));
    }

    #[test]
    fn vary_selects_variants_and_304_merges_headers() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let resp = h(&[
            ("cache-control", "max-age=60"),
            ("vary", "Accept-Language"),
            ("etag", "\"v1\""),
            ("connection", "x-hop"),
            ("x-hop", "1"),
        ]);
        let en = h(&[("accept-language", "en")]);
        let de = h(&[("accept-language", "de")]);
        c.insert(P, &url("/v"), &en, true, StatusCode::OK, &resp, Bytes::from_static(b"en"), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/v"), &de, true, CacheMode::Default, T0), Lookup::Miss));
        c.insert(P, &url("/v"), &de, true, StatusCode::OK, &resp, Bytes::from_static(b"de"), T0, T0, Version::HTTP_11, 0);
        let Lookup::Hit(hit) = c.lookup(P, &url("/v#frag"), &en, true, CacheMode::Default, T0) else { panic!() };
        assert_eq!(hit.body, "en");
        assert!(
            !hit.headers.contains_key("x-hop") && !hit.headers.contains_key(header::CONNECTION),
            "connection-listed fields are not stored"
        );
        assert_eq!(c.usage().0, 2);
        // 304: headers replaced, except Content-Length; the body is kept.
        let merged = c
            .update_from_304(
                &url("/v"),
                hit.id,
                &h(&[("etag", "\"v1\""), ("cache-control", "max-age=120"), ("x-new", "1"), ("content-length", "0")]),
                T0 + 5.0,
                T0 + 5.0,
                true,
            )
            .unwrap();
        assert_eq!(merged.body.as_ref(), b"en");
        assert_eq!(merged.headers["cache-control"], "max-age=120");
        assert_eq!(merged.headers["x-new"], "1");
        assert!(!merged.headers.contains_key(header::CONTENT_LENGTH));
        // A 304 with a different strong ETag does not match: the entry is dropped.
        assert!(c.update_from_304(&url("/v"), hit.id, &h(&[("etag", "\"v2\"")]), T0, T0, true).is_none());
        assert_eq!(c.usage().0, 1);
        c.invalidate(P, &url("/v"));
        assert_eq!(c.usage(), (0, 0));
    }

    #[test]
    fn bounded_bytes_evict_least_recently_used() {
        let body = Bytes::from(vec![0u8; 1000]);
        let fresh = h(&[("cache-control", "max-age=60")]);
        let none = HeaderMap::new();
        let mut c = HttpCache::new(3000, 1500);
        c.insert(P, &url("/1"), &none, true, StatusCode::OK, &fresh, body.clone(), T0, T0, Version::HTTP_11, 0);
        c.insert(P, &url("/2"), &none, true, StatusCode::OK, &fresh, body.clone(), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/1"), &none, true, CacheMode::Default, T0), Lookup::Hit(_))); // /1 now more recent
        c.insert(P, &url("/3"), &none, true, StatusCode::OK, &fresh, body.clone(), T0, T0, Version::HTTP_11, 0);
        assert!(c.usage().1 <= 3000);
        assert!(matches!(c.lookup(P, &url("/2"), &none, true, CacheMode::Default, T0), Lookup::Miss), "LRU evicted");
        assert!(matches!(c.lookup(P, &url("/1"), &none, true, CacheMode::Default, T0), Lookup::Hit(_)));
        c.insert(P, &url("/big"), &none, true, StatusCode::OK, &fresh, Bytes::from(vec![0u8; 2000]), T0, T0, Version::HTTP_11, 0);
        assert!(
            matches!(c.lookup(P, &url("/big"), &none, true, CacheMode::Default, T0), Lookup::Miss),
            "over the per-entry cap"
        );
        c.clear();
        assert_eq!(c.usage(), (0, 0));
    }

    /// Review (perf/network C4): the key is the URL up to its fragment;
    /// an encoded `#` in the path or query stays part of the key.
    #[test]
    fn review_cache_key_slices_off_only_the_fragment() {
        let k = |s: &str| key(&Url::parse(s).unwrap()).to_owned();
        assert_eq!(k("http://a.test/p?q=1#frag"), "http://a.test/p?q=1");
        assert_eq!(k("http://a.test/p?q=%23x#f#g"), "http://a.test/p?q=%23x");
        assert_eq!(k("http://a.test/a%23b"), "http://a.test/a%23b");
        assert_eq!(k("http://a.test/p#"), "http://a.test/p");
        assert_eq!(k("http://u%23:p%23@a.test/"), "http://u%23:p%23@a.test/");
        let mut u = Url::parse("http://a.test/").unwrap();
        u.set_path("/x#y");
        u.set_query(Some("k=#v"));
        assert_eq!(key(&u), {
            let mut c = u.clone();
            c.set_fragment(None);
            String::from(c)
        });
        // Lookups through a fragment hit; a different query does not.
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let req = HeaderMap::new();
        let resp = h(&[("cache-control", "max-age=100")]);
        c.insert(P, &url("/r?q=1#one"), &req, true, StatusCode::OK, &resp, Bytes::from_static(b"x"), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/r?q=1#two"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Hit(_)));
        assert!(matches!(c.lookup(P, &url("/r?q=1"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Hit(_)));
        assert!(matches!(c.lookup(P, &url("/r?q=2#one"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Miss));
        assert!(matches!(c.lookup(P, &url("/r?q=1%23one"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Miss));
        c.invalidate(P, &url("/r?q=1#zzz"));
        assert!(matches!(c.lookup(P, &url("/r?q=1"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Miss));
    }

    /// RFC 9111 §4.2.2 heuristic freshness, §5.2.1.2 `max-stale`, Fetch's cache partitions, and
    /// `No-Vary-Search` keys (WPT fetch/http-cache heuristic, cc-request, split-cache,
    /// no-vary-search, pragma-no-cache-with-cache-control).
    #[test]
    fn heuristics_max_stale_partitions_no_vary_search_and_response_pragma() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let req = HeaderMap::new();
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        let modified = "Sun, 06 Nov 1994 08:44:37 GMT"; // 300 s before Date: a heuristic lifetime of 30 s
        let body = || Bytes::from_static(b"x");
        let ok = StatusCode::OK;

        let heuristic = h(&[("date", date), ("last-modified", modified)]);
        assert!(c.storable(ok, &heuristic, &req, CacheMode::Default));
        c.insert(P, &url("/h"), &req, true, ok, &heuristic, body(), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/h"), &req, true, CacheMode::Default, T0 + 20.0), Lookup::Hit(_)));
        assert!(matches!(c.lookup(P, &url("/h"), &req, true, CacheMode::Default, T0 + 40.0), Lookup::Revalidate(_)));
        // A status that is not cacheable by default is stored only when the response is `public`.
        assert!(!c.storable(StatusCode::CREATED, &heuristic, &req, CacheMode::Default));
        let public = h(&[("date", date), ("last-modified", modified), ("cache-control", "public")]);
        assert!(c.storable(StatusCode::from_u16(299).unwrap(), &public, &req, CacheMode::Default));

        let accepts = |v: &'static str| h(&[("cache-control", v)]);
        c.insert(P, &url("/s"), &req, true, ok, &accepts("max-age=10"), body(), T0, T0, Version::HTTP_11, 0);
        let lookup = |c: &mut HttpCache, r: &HeaderMap, t: f64| c.lookup(P, &url("/s"), r, true, CacheMode::Default, T0 + t);
        assert!(matches!(lookup(&mut c, &accepts("max-stale=100"), 50.0), Lookup::Hit(_)), "40 s stale, 100 allowed");
        assert!(matches!(lookup(&mut c, &accepts("max-stale=100"), 200.0), Lookup::Miss), "190 s stale");
        assert!(matches!(lookup(&mut c, &accepts("max-stale"), 100000.0), Lookup::Hit(_)), "any staleness");
        assert!(matches!(lookup(&mut c, &req, 50.0), Lookup::Miss), "no max-stale: stale and nothing to validate");
        c.insert(P, &url("/m"), &req, true, ok, &accepts("max-age=10, must-revalidate"), body(), T0, T0, Version::HTTP_11, 0);
        let stale = c.lookup(P, &url("/m"), &accepts("max-stale"), true, CacheMode::Default, T0 + 50.0);
        assert!(matches!(stale, Lookup::Miss), "must-revalidate is not served stale");

        // A response stored under one top-level site answers no other site, nor the unpartitioned.
        let fresh = accepts("max-age=100");
        c.insert(Some("https://a.test"), &url("/p"), &req, true, ok, &fresh, body(), T0, T0, Version::HTTP_11, 0);
        let by = |c: &mut HttpCache, p: Option<&str>| c.lookup(p, &url("/p"), &req, true, CacheMode::Default, T0 + 1.0);
        assert!(matches!(by(&mut c, Some("https://a.test")), Lookup::Hit(_)));
        assert!(matches!(by(&mut c, Some("https://b.test")), Lookup::Miss));
        assert!(matches!(by(&mut c, None), Lookup::Miss));
        c.invalidate(Some("https://b.test"), &url("/p"));
        assert!(matches!(by(&mut c, Some("https://a.test")), Lookup::Hit(_)), "another site's unsafe request leaves it");
        c.invalidate(Some("https://a.test"), &url("/p"));
        assert!(matches!(by(&mut c, Some("https://a.test")), Lookup::Miss));

        // `No-Vary-Search: params=("a")`: URLs differing only in `a` share the entry.
        let nvs = h(&[("cache-control", "max-age=100"), ("no-vary-search", "params=(\"a\")")]);
        c.insert(P, &url("/n?a=1&b=2"), &req, true, ok, &nvs, body(), T0, T0, Version::HTTP_11, 0);
        let at = |c: &mut HttpCache, u: &str| c.lookup(P, &url(u), &req, true, CacheMode::Default, T0 + 1.0);
        assert!(matches!(at(&mut c, "/n?a=9&b=2"), Lookup::Hit(_)));
        assert!(matches!(at(&mut c, "/n?b=2"), Lookup::Hit(_)));
        assert!(matches!(at(&mut c, "/n?a=9&b=3"), Lookup::Miss));
        assert!(matches!(at(&mut c, "/n"), Lookup::Miss));
        assert!(matches!(at(&mut c, "/other?a=1&b=2"), Lookup::Miss));
        c.clear();
        assert!(matches!(at(&mut c, "/n?a=9&b=2"), Lookup::Miss), "the index goes with the entries");

        // A response's `Pragma: no-cache` keeps it from being reused, unless it is `immutable`.
        let pragma = h(&[("cache-control", "max-age=100"), ("pragma", "no-cache")]);
        c.insert(P, &url("/pr"), &req, true, ok, &pragma, body(), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/pr"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Miss));
        let immutable = h(&[("cache-control", "max-age=100, immutable"), ("pragma", "no-cache")]);
        c.insert(P, &url("/im"), &req, true, ok, &immutable, body(), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/im"), &req, true, CacheMode::Default, T0 + 1.0), Lookup::Hit(_)));
    }

    /// Review fixes: an unknown partition shares nothing, one partition's inserts leave another's
    /// variants alone, `No-Vary-Search` keys stay bounded and are forgotten with their entries,
    /// invalidation reaches the equivalent URLs, and heuristics are limited.
    #[test]
    fn unknown_partitions_variant_caps_nvs_bounds_invalidation_and_heuristic_scope() {
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        let req = HeaderMap::new();
        let fresh = h(&[("cache-control", "max-age=100")]);
        let ok = StatusCode::OK;
        let body = || Bytes::from_static(b"x");

        // Two unrelated documents whose site is unknown neither store nor see each other's responses.
        c.insert(None, &url("/u"), &req, true, ok, &fresh, body(), T0, T0, Version::HTTP_11, 0);
        assert_eq!(c.usage().0, 0, "nothing is stored without a partition");
        assert!(matches!(c.lookup(None, &url("/u"), &req, true, CacheMode::Default, T0), Lookup::Miss));
        c.insert(P, &url("/u"), &req, true, ok, &fresh, body(), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(None, &url("/u"), &req, true, CacheMode::Default, T0), Lookup::Miss));

        // Variants: one partition filling its share does not evict another's.
        let vary = h(&[("cache-control", "max-age=100"), ("vary", "x-v")]);
        let with = |v: &'static str| h(&[("x-v", v)]);
        c.insert(Some("http://b.test"), &url("/v"), &with("0"), true, ok, &vary, body(), T0, T0, Version::HTTP_11, 0);
        for v in ["1", "2", "3", "4", "5", "6"] {
            c.insert(P, &url("/v"), &with(v), true, ok, &vary, body(), T0, T0, Version::HTTP_11, 0);
        }
        assert!(matches!(c.lookup(Some("http://b.test"), &url("/v"), &with("0"), true, CacheMode::Default, T0), Lookup::Hit(_)));
        assert!(matches!(c.lookup(P, &url("/v"), &with("1"), true, CacheMode::Default, T0), Lookup::Miss), "its own LRU went");
        assert!(matches!(c.lookup(P, &url("/v"), &with("6"), true, CacheMode::Default, T0), Lookup::Hit(_)));

        // 10,000 distinct queries of one `No-Vary-Search` path: the index stays small (counted, not timed).
        let nvs = h(&[("cache-control", "max-age=100"), ("no-vary-search", "params=(\"x\")")]);
        for i in 0..10_000 {
            c.insert(P, &url(&format!("/n?y={i}&x=1")), &req, true, ok, &nvs, body(), T0, T0, Version::HTTP_11, 0);
        }
        let indexed: usize = c.nvs_index.values().map(Vec::len).sum();
        assert!(indexed <= NVS_KEYS_PER_PATH, "{indexed} keys indexed");
        c.clear();
        assert!(c.nvs_index.is_empty());

        // Evicted entries leave the index with their key.
        let mut small = HttpCache::new(2000, 1000);
        for i in 0..20 {
            small.insert(P, &url(&format!("/e{i}?x=1")), &req, true, ok, &nvs, Bytes::from(vec![0u8; 400]), T0, T0, Version::HTTP_11, 0);
        }
        let live: usize = small.usage().0;
        let indexed: usize = small.nvs_index.values().map(Vec::len).sum();
        assert!(indexed <= live, "{indexed} indexed, {live} stored");

        // A variant of the matched key without a variance cannot answer for another URL, and an unsafe
        // request invalidates the equivalent URLs' entries.
        let mut c = HttpCache::new(1 << 20, 1 << 20);
        c.insert(P, &url("/q?x=1&k=1"), &req, true, ok, &nvs, body(), T0, T0, Version::HTTP_11, 0);
        assert!(matches!(c.lookup(P, &url("/q?x=2&k=1"), &req, true, CacheMode::Default, T0), Lookup::Hit(_)));
        c.invalidate(P, &url("/q?x=3&k=1"));
        assert_eq!(c.usage().0, 0, "the equivalent URL's entry went with it");
        assert!(c.nvs_index.is_empty());
        c.insert(P, &url("/q?x=1&k=1"), &req, true, ok, &nvs, body(), T0, T0, Version::HTTP_11, 0);
        c.invalidate(P, &url("/q?x=3&k=2"));
        assert_eq!(c.usage().0, 1, "not equivalent: kept");

        // Heuristic scope: no `public` 5xx, no heuristic lifetime for an authorized request.
        let date = "Sun, 06 Nov 1994 08:49:37 GMT";
        let lm = h(&[("date", date), ("last-modified", "Sun, 06 Nov 1994 08:44:37 GMT"), ("cache-control", "public")]);
        assert!(!c.storable(StatusCode::SERVICE_UNAVAILABLE, &lm, &req, CacheMode::Default));
        assert!(c.storable(StatusCode::from_u16(299).unwrap(), &lm, &req, CacheMode::Default));
        let plain = h(&[("date", date), ("last-modified", "Sun, 06 Nov 1994 08:44:37 GMT")]);
        c.insert(P, &url("/a1"), &h(&[("authorization", "x")]), true, ok, &plain, body(), T0, T0, Version::HTTP_11, 0);
        let sent = h(&[("authorization", "x")]);
        assert!(matches!(c.lookup(P, &url("/a1"), &sent, true, CacheMode::Default, T0 + 5.0), Lookup::Revalidate(_)));
    }
}
