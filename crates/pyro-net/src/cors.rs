//! CORS (Fetch §3.2): safelisting, preflight construction/validation and the
//! response CORS check. The IO thread applies these; a small preflight cache
//! avoids repeated OPTIONS round-trips.

use std::time::{Duration, Instant};

use http::{header, HeaderMap, HeaderValue, Method};
use rustc_hash::FxHashMap;
use url::Url;

use crate::request::{Credentials, Destination, EmbedderPolicy, Request, RequestMode};

pub fn same_origin(a: &Url, b: &Url) -> bool {
    // A tuple origin compared in place: `Url::origin` allocates its host,
    // and every request asks (CORS, referrer, `Sec-Fetch-Site`).
    let tuple = |u: &Url| matches!(u.scheme(), "http" | "https" | "ws" | "wss" | "ftp");
    if tuple(a) && tuple(b) {
        return a.scheme() == b.scheme()
            && a.host() == b.host()
            && a.port_or_known_default() == b.port_or_known_default();
    }
    a.origin() == b.origin()
}

const CROSS_ORIGIN_RESOURCE_POLICY: header::HeaderName =
    header::HeaderName::from_static("cross-origin-resource-policy");

/// Fetch "cross-origin resource policy check" (without COEP): whether the
/// response at `url` (a redirect included) to a `no-cors` request is blocked
/// by its `Cross-Origin-Resource-Policy` header. The value is compared byte
/// for byte as the header list's combined value, so a repeated or unknown
/// value (`same, same-origin`, `SAME-ORIGIN`) allows.
///
/// With the requester's embedder policy `require-corp` (HTML § 7.1.4, Fetch "cross-origin resource policy
/// check" step 6) a response without a usable policy header (none, repeated or not one of the
/// three values) counts as `same-origin`, so another origin's response needs `cross-origin`.
/// `credentialless` skips that default for subresources (its cross-origin `no-cors` requests carry no
/// credentials, `Request::hop_credentials`) but not for a nested navigation, and neither applies to a response that is not HTTP(S) (`data:`,
/// `blob:`, files).
pub fn corp_blocks(req: &Request, url: &Url, headers: &HeaderMap) -> bool {
    corp_blocks_under(req, url, headers, req.defaults.embedder_policy)
}

/// [`corp_blocks`] for the policy `embedder` instead of the request's enforced one: the check of
/// the report-only policy, which decides whether a violation is reported (it blocks nothing).
pub fn corp_blocks_under(req: &Request, url: &Url, headers: &HeaderMap, embedder: EmbedderPolicy) -> bool {
    // Fetch "cross-origin resource policy check" `forNavigation`: a nested navigation's response is
    // checked for the embedding document, whose policy is not `unsafe-none`.
    let for_navigation = req.mode == RequestMode::Navigate
        && req.destination == Destination::Iframe
        && embedder != EmbedderPolicy::UnsafeNone;
    if req.mode != RequestMode::NoCors && !for_navigation {
        return false;
    }
    // A browser-initiated request has no initiator to protect.
    let origin = if for_navigation { req.defaults.embedder_origin.as_deref() } else { req.origin.as_deref() };
    let Some(origin) = origin else { return false };
    let default_same_origin = matches!(url.scheme(), "http" | "https")
        && (embedder == EmbedderPolicy::RequireCorp || (for_navigation && embedder == EmbedderPolicy::Credentialless));
    let mut values = headers.get_all(CROSS_ORIGIN_RESOURCE_POLICY).iter();
    // A repeated header is a combined value no policy matches.
    let header: Option<&[u8]> = match (values.next(), values.next()) {
        (Some(policy), None) => Some(policy.as_bytes()),
        _ => None,
    };
    let policy: &[u8] = match header {
        Some(known @ (b"same-origin" | b"same-site" | b"cross-origin")) => known,
        _ if default_same_origin => b"same-origin",
        _ => return false,
    };
    // "null" (an opaque origin) parses to an error: same-origin and
    // same-site with nothing.
    let origin = Url::parse(origin).ok();
    match policy {
        b"same-origin" => !origin.is_some_and(|o| same_origin(&o, url)),
        b"same-site" => {
            let Some(o) = origin else { return true };
            let schemelessly_same_site = match (o.host_str(), url.host_str()) {
                (Some(a), Some(b)) => crate::cookies::site_of(a).eq_ignore_ascii_case(crate::cookies::site_of(b)),
                _ => false,
            };
            // An `http:` document cannot read a same-site `https:` resource.
            !(schemelessly_same_site && (o.scheme() == "https" || url.scheme() != "https"))
        }
        _ => false,
    }
}

fn safelisted_content_type(v: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(v) else { return false };
    let essence = s.split(';').next().unwrap_or("").trim();
    essence.eq_ignore_ascii_case("application/x-www-form-urlencoded")
        || essence.eq_ignore_ascii_case("multipart/form-data")
        || essence.eq_ignore_ascii_case("text/plain")
}

fn has_unsafe_byte(v: &[u8]) -> bool {
    v.iter().any(|&b| {
        (b < 0x20 && b != b'\t')
            || matches!(
                b,
                b'"' | b'(' | b')' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'{' | b'}' | 0x7f
            )
    })
}

/// ASCII digits with at most one `.` between or after them (`35`, `1.0`, `2.`): a client-hint number.
fn is_decimal_number(v: &[u8]) -> bool {
    !v.is_empty()
        && v[0].is_ascii_digit()
        && v.iter().all(|&b| b.is_ascii_digit() || b == b'.')
        && v.iter().filter(|&&b| b == b'.').count() <= 1
}

/// CORS-safelisted request-header check.
pub fn is_safelisted_header(name: &str, value: &HeaderValue) -> bool {
    let v = value.as_bytes();
    if v.len() > 128 {
        return false;
    }
    match name {
        "accept" => !has_unsafe_byte(v),
        "accept-language" | "content-language" => {
            v.iter().all(|&b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'='))
        }
        "content-type" => !has_unsafe_byte(v) && safelisted_content_type(v),
        // Client-hint request headers (Network Information, Device Memory, Save-Data and the viewport
        // hints) are safelisted by Chrome (cors/client-hint-request-headers-2.tentative.htm): a page
        // sends them in a simple cross-origin request without a preflight. Only the value shapes a
        // browser sends are accepted (stricter than "no unsafe byte"), so a script cannot carry
        // free text through them without a preflight.
        "save-data" => v == b"on",
        "device-memory" | "dpr" | "width" | "viewport-width" | "rtt" | "downlink" => is_decimal_number(v),
        "ect" => matches!(v, b"slow-2g" | b"2g" | b"3g" | b"4g"),
        _ => false,
    }
}

/// CORS-safelisted request-header check, `Range` included: a simple range
/// (`bytes=N-` or `bytes=N-M`, no whitespace). [`is_safelisted_header`]
/// leaves it out, as the no-cors guards (which call it) must.
pub fn is_cors_safelisted_header(name: &str, value: &HeaderValue) -> bool {
    is_safelisted_header(name, value)
        || (name == "range"
            // Fetch: a safelisted value is at most 128 bytes.
            && value.len() <= 128
            && crate::range::parse_single_range_with(value.as_bytes(), false).is_some_and(|(start, _)| start.is_some()))
}

/// The `Accept-Signature` the browser adds to a request with Ed25519 integrity metadata
/// (`sig0=("unencoded-digest";sf);keyid="...";tag="ed25519-integrity"`, Signature-based SRI): not
/// one of the author's headers, it takes no preflight.
fn is_sri_accept_signature(name: &str, value: &HeaderValue) -> bool {
    name == "accept-signature"
        && value.to_str().is_ok_and(|v| v.starts_with("sig0=(\"unencoded-digest\";sf);keyid=\"") && v.ends_with("tag=\"ed25519-integrity\""))
}

/// Fetch: the most bytes the values of all CORS-safelisted request headers of a request may add up to.
const MAX_SAFELISTED_BYTES: usize = 1024;

/// Fetch "CORS-unsafe request-header names" of `headers`: those that need a
/// preflight, lowercased and sorted.
///
/// Fetch step 2.4-2.5: the values of the safelisted headers together may not exceed 1024 bytes; past that
/// every header counts as unsafe, safelisted or not (a script cannot spread a long payload over many
/// safelisted headers to avoid a preflight).
pub fn cors_unsafe_header_names(headers: &HeaderMap) -> Vec<String> {
    let mut safelisted_bytes = 0usize;
    let mut names: Vec<String> = headers
        .iter()
        .filter(|(n, v)| {
            if is_sri_accept_signature(n.as_str(), v) || n.as_str().eq_ignore_ascii_case("sec-purpose") {
                return false;
            }
            let safe = is_cors_safelisted_header(n.as_str(), v);
            if safe {
                safelisted_bytes = safelisted_bytes.saturating_add(v.len());
            }
            !safe
        })
        .map(|(n, _)| n.as_str().to_owned())
        .collect();
    if safelisted_bytes > MAX_SAFELISTED_BYTES {
        names.extend(
            headers
                .iter()
                .filter(|(n, v)| is_cors_safelisted_header(n.as_str(), v) && !is_sri_accept_signature(n.as_str(), v))
                .map(|(n, _)| n.as_str().to_owned()),
        );
    }
    names.sort();
    names.dedup();
    names
}

/// Headers that a no-cors request may not carry, lowercased and sorted.
pub fn unsafe_header_names(headers: &HeaderMap) -> Vec<String> {
    let mut names: Vec<String> = headers
        .iter()
        .filter(|(n, v)| !is_safelisted_header(n.as_str(), v))
        .map(|(n, _)| n.as_str().to_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Requests without an initiator are browser-owned. An opaque or invalid
/// serialized initiator never becomes same-origin merely because URL parsing failed.
pub fn is_same_origin_request(req: &Request) -> bool {
    req.origin.as_deref().is_none_or(|o| Url::parse(o).is_ok_and(|o| same_origin(&o, &req.url)))
}

/// Whether a request needs CORS processing at all.
pub fn is_cors_request(req: &Request, _origin_url: Option<&Url>) -> bool {
    req.mode == RequestMode::Cors && !is_same_origin_request(req)
}

pub fn needs_preflight(req: &Request) -> bool {
    if !matches!(req.method, Method::GET | Method::HEAD | Method::POST) {
        return true;
    }
    // Script cannot add a header to an EventSource request. Of what its list holds, `Last-Event-ID` (set
    // from the stream's own `id` fields on a reconnection) and `Cache-Control` (a client that still puts it
    // there) are the user agent's own, not author request headers that call for a preflight; Chrome sends
    // none for them. Only these two names are exempt: any other unsafe header still makes one.
    let is_event_source = req.destination == Destination::EventSource;
    let mut safelisted_bytes = 0usize;
    for (n, v) in &req.headers {
        let name = n.as_str();
        if is_sri_accept_signature(name, v) || name.eq_ignore_ascii_case("sec-purpose") {
            continue;
        }
        if is_cors_safelisted_header(name, v) {
            safelisted_bytes = safelisted_bytes.saturating_add(v.len());
        } else if !(is_event_source && matches!(name, "last-event-id" | "cache-control")) {
            return true;
        }
    }
    if safelisted_bytes > MAX_SAFELISTED_BYTES {
        return req.headers.iter().any(|(n, v)| {
            let name = n.as_str();
            is_cors_safelisted_header(name, v)
                && !is_sri_accept_signature(name, v)
                && !(is_event_source && matches!(name, "last-event-id" | "cache-control"))
        });
    }
    false
}

pub fn preflight_request_headers(req: &Request, origin: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(origin) {
        h.insert(header::ORIGIN, v);
    }
    if let Ok(v) = HeaderValue::from_str(req.method.as_str()) {
        h.insert(header::ACCESS_CONTROL_REQUEST_METHOD, v);
    }
    let names = cors_unsafe_header_names(&req.headers);
    if !names.is_empty() {
        if let Ok(v) = HeaderValue::from_str(&names.join(",")) {
            h.insert(header::ACCESS_CONTROL_REQUEST_HEADERS, v);
        }
    }
    h.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    h
}

/// Response CORS check.
pub fn cors_check(headers: &HeaderMap, origin: &str, credentials: Credentials) -> Result<(), String> {
    // Fetch "CORS check": the header's values combined, so several header lines
    // (`*` and an origin) are one value equal to neither and fail.
    let mut lines = headers.get_all(header::ACCESS_CONTROL_ALLOW_ORIGIN).iter();
    let acao = lines
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or("No 'Access-Control-Allow-Origin' header is present on the requested resource")?;
    if lines.next().is_some() {
        return Err("The 'Access-Control-Allow-Origin' header contains multiple values, but only one is allowed".into());
    }
    if credentials != Credentials::Include && acao == "*" {
        return Ok(());
    }
    if acao != origin {
        return Err(format!(
            "The 'Access-Control-Allow-Origin' header has a value '{acao}' that is not equal to the supplied origin"
        ));
    }
    if credentials == Credentials::Include {
        let acac = headers.get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS).and_then(|v| v.to_str().ok());
        if acac != Some("true") {
            return Err(
                "The value of 'Access-Control-Allow-Credentials' must be 'true' when credentials mode is 'include'"
                    .into(),
            );
        }
    }
    Ok(())
}

fn list(headers: &HeaderMap, name: header::HeaderName) -> Vec<String> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|s| s.trim_matches(|c| c == ' ' || c == '\t').to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// An HTTP token (RFC 9110 `tchar`s), as a method or header field name.
fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

#[derive(Clone, Debug)]
struct PreflightEntry {
    methods: Vec<String>,
    headers: Vec<String>,
    any_method: bool,
    any_header: bool,
    expires: Instant,
}

/// Validates a preflight response and returns the cache entry.
fn validate_preflight(status: u16, resp: &HeaderMap, req: &Request, origin: &str) -> Result<PreflightEntry, String> {
    if !(200..300).contains(&status) {
        return Err(format!("Response to preflight request doesn't pass access control check: status {status}"));
    }
    cors_check(resp, origin, req.credentials)?;
    let methods = list(resp, header::ACCESS_CONTROL_ALLOW_METHODS);
    let headers: Vec<String> =
        list(resp, header::ACCESS_CONTROL_ALLOW_HEADERS).into_iter().map(|h| h.to_ascii_lowercase()).collect();
    // Fetch "CORS-preflight fetch": either list failing to parse (`#method`, `#field-name`:
    // tokens) is a network error, a value line `list` skips (not visible ASCII) included.
    let unreadable = [header::ACCESS_CONTROL_ALLOW_METHODS, header::ACCESS_CONTROL_ALLOW_HEADERS]
        .into_iter()
        .any(|name| resp.get_all(name).iter().any(|v| v.to_str().is_err()));
    if unreadable {
        return Err("Invalid value in the preflight response's allow lists".into());
    }
    if let Some(bad) = methods.iter().chain(&headers).find(|t| !is_token(t)) {
        return Err(format!("Invalid token '{bad}' in the preflight response's allow lists"));
    }
    let wildcard_ok = req.credentials != Credentials::Include;
    let any_method = wildcard_ok && methods.iter().any(|m| m == "*");
    let any_header = wildcard_ok && headers.iter().any(|h| h == "*");
    let m = req.method.as_str();
    if !matches!(req.method, Method::GET | Method::HEAD | Method::POST)
        && !any_method
        && !methods.iter().any(|x| x == m)
    {
        return Err(format!("Method {m} is not allowed by Access-Control-Allow-Methods in preflight response"));
    }
    for h in cors_unsafe_header_names(&req.headers) {
        // Authorization is never covered by the wildcard.
        let wild = any_header && h != "authorization";
        if !wild && !headers.contains(&h) {
            return Err(format!(
                "Request header field {h} is not allowed by Access-Control-Allow-Headers in preflight response"
            ));
        }
    }
    let max_age = match resp.get(header::ACCESS_CONTROL_MAX_AGE).and_then(|v| v.to_str().ok()).map(str::trim) {
        Some(v) => match v.parse::<i64>() {
            Ok(n) if n <= 0 => 0,
            Ok(n) => (n as u64).min(7200),
            Err(_) => 5,
        },
        None => 5,
    };
    Ok(PreflightEntry {
        methods,
        headers,
        any_method,
        any_header,
        expires: Instant::now() + Duration::from_secs(max_age),
    })
}

#[derive(Eq)]
struct PreflightKey {
    origin: String,
    url: String,
    credentials: bool,
    partition: Option<String>,
    cross_site_ancestor: bool,
}

trait PreflightKeyLike {
    fn parts(&self) -> (&str, &str, bool, Option<&str>, bool);
}

impl PreflightKeyLike for PreflightKey {
    #[inline]
    fn parts(&self) -> (&str, &str, bool, Option<&str>, bool) {
        (&self.origin, &self.url, self.credentials, self.partition.as_deref(), self.cross_site_ancestor)
    }
}

struct PreflightKeyRef<'a>(&'a str, &'a str, bool, Option<&'a str>, bool);

impl PreflightKeyLike for PreflightKeyRef<'_> {
    #[inline]
    fn parts(&self) -> (&str, &str, bool, Option<&str>, bool) {
        (self.0, self.1, self.2, self.3, self.4)
    }
}

impl<'a> std::borrow::Borrow<dyn PreflightKeyLike + 'a> for PreflightKey {
    #[inline]
    fn borrow(&self) -> &(dyn PreflightKeyLike + 'a) {
        self
    }
}

impl PartialEq for PreflightKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl std::hash::Hash for PreflightKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl PartialEq for dyn PreflightKeyLike + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Eq for dyn PreflightKeyLike + '_ {}

impl std::hash::Hash for dyn PreflightKeyLike + '_ {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

/// Preflight cache keyed by `(origin, url, credentials, partition_key, cross_site_ancestor)`
/// (Fetch § 4.5.3 CORS-preflight cache).
#[derive(Default)]
pub struct PreflightCache {
    map: FxHashMap<PreflightKey, PreflightEntry>,
}

const PREFLIGHT_CACHE_CAP: usize = 1024;

impl PreflightCache {
    fn key(req: &Request, origin: &str) -> PreflightKey {
        let partition = req.pool_partition.clone().or_else(|| req.top_level_site.clone());
        PreflightKey {
            origin: origin.to_owned(),
            url: req.url.as_str().to_owned(),
            credentials: req.credentials == Credentials::Include,
            partition,
            cross_site_ancestor: req.cross_site_ancestor,
        }
    }

    #[inline]
    fn key_ref<'a>(req: &'a Request, origin: &'a str) -> PreflightKeyRef<'a> {
        let partition = req.pool_partition.as_deref().or(req.top_level_site.as_deref());
        PreflightKeyRef(
            origin,
            req.url.as_str(),
            req.credentials == Credentials::Include,
            partition,
            req.cross_site_ancestor,
        )
    }

    /// True if a fresh cache entry covers the request's method and headers.
    pub fn covers(&mut self, req: &Request, origin: &str) -> bool {
        if self.map.is_empty() {
            return false;
        }
        let kr = Self::key_ref(req, origin);
        let lookup: &dyn PreflightKeyLike = &kr;
        let Some(e) = self.map.get(lookup) else { return false };
        if e.expires <= Instant::now() {
            self.map.remove(lookup);
            return false;
        }
        let m = req.method.as_str();
        let method_ok = matches!(req.method, Method::GET | Method::HEAD | Method::POST)
            || e.any_method
            || e.methods.iter().any(|x| x == m);
        if !method_ok {
            return false;
        }
        let header_allowed = |name: &str| (e.any_header && name != "authorization") || e.headers.iter().any(|h| h == name);
        let mut safelisted_bytes = 0usize;
        for (n, v) in &req.headers {
            let name = n.as_str();
            if is_sri_accept_signature(name, v) || name.eq_ignore_ascii_case("sec-purpose") {
                continue;
            }
            if is_cors_safelisted_header(name, v) {
                safelisted_bytes = safelisted_bytes.saturating_add(v.len());
            } else if !header_allowed(name) {
                return false;
            }
        }
        if safelisted_bytes > MAX_SAFELISTED_BYTES {
            return req.headers.iter().all(|(n, v)| {
                let name = n.as_str();
                !is_cors_safelisted_header(name, v) || is_sri_accept_signature(name, v) || header_allowed(name)
            });
        }
        true
    }
    pub fn record(&mut self, status: u16, resp: &HeaderMap, req: &Request, origin: &str) -> Result<(), String> {
        let entry = validate_preflight(status, resp, req, origin)?;
        if self.map.len() >= PREFLIGHT_CACHE_CAP {
            let now = Instant::now();
            self.map.retain(|_, e| e.expires > now);
            if self.map.len() >= PREFLIGHT_CACHE_CAP {
                self.map.clear();
            }
        }
        self.map.insert(Self::key(req, origin), entry);
        Ok(())
    }
    /// Removes the cached entry matching `(origin, url, credentials)` (Fetch "clear" on network error).
    pub fn clear(&mut self, req: &Request, origin: &str) {
        if self.map.is_empty() {
            return;
        }
        let kr = Self::key_ref(req, origin);
        self.map.remove(&kr as &dyn PreflightKeyLike);
    }
}

/// CORS-safelisted response header names plus Access-Control-Expose-Headers,
/// for filtering what a `cors` response exposes to script.
pub fn exposed_response_headers(headers: &HeaderMap, credentials: Credentials) -> Vec<String> {
    let mut out: Vec<String> =
        ["cache-control", "content-language", "content-length", "content-type", "expires", "last-modified", "pragma"]
            .iter()
            .map(|s| s.to_string())
            .collect();
    // Fetch "CORS-exposed header-name list": every header line must be ASCII and every
    // comma-separated item must be a valid HTTP token; any invalid item invalidates the list.
    let all_ascii = headers.get_all(header::ACCESS_CONTROL_EXPOSE_HEADERS).iter().all(|v| v.to_str().is_ok());
    let expose = if all_ascii { list(headers, header::ACCESS_CONTROL_EXPOSE_HEADERS) } else { Vec::new() };
    if expose.iter().all(|h| is_token(h)) {
        if credentials != Credentials::Include && expose.iter().any(|h| h == "*") {
            out.extend(headers.keys().map(|k| k.as_str().to_owned()));
        } else {
            out.extend(expose.into_iter().map(|h| h.to_ascii_lowercase()));
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod preflight_tests {
    use super::*;

    fn get(destination: Destination, headers: &[(&'static str, &'static str)]) -> Request {
        let mut req = Request::get(Url::parse("https://other.test/stream").unwrap(), destination);
        for (name, value) in headers {
            req.headers.insert(header::HeaderName::from_static(name), HeaderValue::from_static(value));
        }
        req
    }

    #[test]
    fn only_the_headers_the_browser_adds_to_an_event_source_are_exempt() {
        let own = [("last-event-id", "7"), ("cache-control", "no-cache")];
        assert!(!needs_preflight(&get(Destination::EventSource, &own)));
        // The same headers on a fetch() still preflight, and so does any other header on an EventSource.
        assert!(needs_preflight(&get(Destination::Fetch, &own)));
        assert!(needs_preflight(&get(Destination::EventSource, &[("last-event-id", "7"), ("x-custom", "1")])));
        assert!(needs_preflight(&get(Destination::EventSource, &[("authorization", "x")])));
        assert!(!needs_preflight(&get(Destination::EventSource, &[])));
    }
}

#[cfg(test)]
mod client_hint_tests {
    use super::*;

    fn safe(name: &str, value: &str) -> bool {
        is_safelisted_header(name, &HeaderValue::from_str(value).unwrap())
    }

    #[test]
    fn safelisted_values_over_1024_bytes_in_total_make_every_safelisted_header_unsafe() {
        let long = |c: char| HeaderValue::from_str(&c.to_string().repeat(128)).unwrap();
        let number = HeaderValue::from_str(&format!("2.{}", "0".repeat(126))).unwrap();
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT, long('a'));
        h.insert(header::ACCEPT_LANGUAGE, long('b'));
        h.insert(header::CONTENT_LANGUAGE, long('c'));
        for name in ["device-memory", "dpr", "width", "viewport-width"] {
            h.insert(header::HeaderName::from_static(name), number.clone());
        }
        // 7 x 128 = 896 bytes: within the limit, nothing needs a preflight.
        assert!(cors_unsafe_header_names(&h).is_empty());
        // Two more bring it to 1152: every one of them is unsafe now, and an unsafe header still is.
        h.insert(header::HeaderName::from_static("rtt"), number.clone());
        h.insert(header::HeaderName::from_static("downlink"), number);
        h.insert(header::HeaderName::from_static("x-custom"), HeaderValue::from_static("1"));
        let names = cors_unsafe_header_names(&h);
        assert_eq!(names.len(), 10, "{names:?}");
        assert!(names.contains(&"accept".to_owned()) && names.contains(&"x-custom".to_owned()));
    }

    #[test]
    fn client_hint_request_headers_are_safelisted_with_browser_shaped_values() {
        assert!(safe("save-data", "on"));
        assert!(safe("device-memory", "1.0"));
        assert!(safe("dpr", "2.0"));
        assert!(safe("width", "35"));
        assert!(safe("viewport-width", "42"));
        assert!(safe("rtt", "1"));
        assert!(safe("downlink", "1.0"));
        assert!(safe("ect", "2g"));
        assert!(!safe("save-data", "off"));
        assert!(!safe("width", "wide"));
        assert!(!safe("dpr", "1.2.3"));
        assert!(!safe("ect", "5g"));
    }

    #[test]
    fn preflight_cache_is_partitioned_by_top_level_site_and_cross_site_ancestor() {
        let mut cache = PreflightCache::default();
        let mut resp = HeaderMap::new();
        resp.insert("access-control-allow-origin", HeaderValue::from_static("https://a.test"));
        resp.insert("access-control-allow-headers", HeaderValue::from_static("x-print"));

        let make_req = |top: &str, cross: bool| {
            let mut req = Request::get(Url::parse("https://other.test/stream").unwrap(), Destination::Fetch);
            req.headers.insert(header::HeaderName::from_static("x-print"), HeaderValue::from_static("1"));
            req.top_level_site = Some(top.into());
            req.cross_site_ancestor = cross;
            req
        };

        let req_a = make_req("https://a.test", false);
        cache.record(200, &resp, &req_a, "https://a.test").unwrap();
        assert!(cache.covers(&req_a, "https://a.test"));

        let req_b = make_req("https://b.test", false);
        assert!(!cache.covers(&req_b, "https://a.test"));

        let req_cross = make_req("https://a.test", true);
        assert!(!cache.covers(&req_cross, "https://a.test"));
    }
}
