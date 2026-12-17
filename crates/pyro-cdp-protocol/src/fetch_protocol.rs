//! Engine-independent `Fetch` domain state: `Fetch.enable` patterns, the
//! wildcard matcher and the paused-request table. Ported from upstream
//! `src/server/cdp/domains/fetch.zig` (`InterceptState`).
//!
//! Playwright 1.59 enables `{urlPattern:"*", requestStage:"Request"}` with
//! `handleAuthRequests:true` whenever a route is installed and expects a
//! `Fetch.requestPaused` for every request (including the Document), answered
//! by continue/fulfill/fail/continueWithAuth.

use serde::Deserialize;

use crate::fast_hash::FastMap;
use crate::msg::{CdpError, CdpResult};

/// Resource types as the Fetch domain reports them. Chrome's Fetch domain
/// does not tell XHR, fetch() and EventSource apart: all pause as `XHR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum ResourceType {
    Document,
    Stylesheet,
    Image,
    Media,
    Font,
    Script,
    TextTrack,
    XHR,
    Fetch,
    Prefetch,
    EventSource,
    WebSocket,
    Manifest,
    SignedExchange,
    Ping,
    CSPViolationReport,
    Preflight,
    FedCM,
    Other,
}

impl ResourceType {
    /// Type reported in `Fetch.requestPaused` for a request of this kind.
    pub fn fetch_reported(self) -> Self {
        match self {
            ResourceType::Fetch | ResourceType::EventSource => ResourceType::XHR,
            other => other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ResourceType::Document => "Document",
            ResourceType::Stylesheet => "Stylesheet",
            ResourceType::Image => "Image",
            ResourceType::Media => "Media",
            ResourceType::Font => "Font",
            ResourceType::Script => "Script",
            ResourceType::TextTrack => "TextTrack",
            ResourceType::XHR => "XHR",
            ResourceType::Fetch => "Fetch",
            ResourceType::Prefetch => "Prefetch",
            ResourceType::EventSource => "EventSource",
            ResourceType::WebSocket => "WebSocket",
            ResourceType::Manifest => "Manifest",
            ResourceType::SignedExchange => "SignedExchange",
            ResourceType::Ping => "Ping",
            ResourceType::CSPViolationReport => "CSPViolationReport",
            ResourceType::Preflight => "Preflight",
            ResourceType::FedCM => "FedCM",
            ResourceType::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub enum RequestStage {
    #[default]
    Request,
    Response,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPattern {
    #[serde(default = "star")]
    pub url_pattern: String,
    #[serde(default)]
    pub resource_type: Option<ResourceType>,
    #[serde(default)]
    pub request_stage: RequestStage,
}

fn star() -> String {
    "*".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnableParams {
    /// Omitted means every request; an explicit empty list means none.
    #[serde(default)]
    pub patterns: Option<Vec<RequestPattern>>,
    #[serde(default)]
    pub handle_auth_requests: bool,
}

/// Longest accepted `urlPattern`, bounding matcher work per request.
pub const MAX_PATTERN_LEN: usize = 2048;
/// Most patterns accepted by one `Fetch.enable`.
pub const MAX_PATTERNS: usize = 64;
/// Most requests that may wait for a decision at once; further matching
/// requests should be failed by the engine instead of parked.
pub const MAX_PAUSED: usize = 4096;

/// Interception state for the session that enabled `Fetch`.
pub struct InterceptState<T> {
    patterns: Vec<RequestPattern>,
    /// `patterns[i].url_pattern`, classified once at `enable`.
    matchers: Vec<UrlMatcher>,
    pub handle_auth_requests: bool,
    waiting: FastMap<u64, T>,
    next_id: u64,
}

impl<T> Default for InterceptState<T> {
    fn default() -> Self {
        Self {
            patterns: Vec::new(),
            matchers: Vec::new(),
            handle_auth_requests: false,
            waiting: FastMap::default(),
            next_id: 1,
        }
    }
}

/// How a `urlPattern` matches, decided once so each request does not rescan
/// the pattern for wildcards and escapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlMatcher {
    /// `*`.
    Any,
    /// No wildcard: equality.
    Exact,
    /// `prefix*`.
    Prefix,
    /// `*suffix`.
    Suffix,
    /// `*middle*`.
    Contains,
    /// Anything else: [`wildcard_match`].
    Glob,
}

impl UrlMatcher {
    fn classify(pattern: &str) -> Self {
        if pattern == "*" {
            return UrlMatcher::Any;
        }
        let p = pattern.as_bytes();
        if p.contains(&b'?') || p.contains(&b'\\') {
            return UrlMatcher::Glob;
        }
        let stars = p.iter().filter(|&&c| c == b'*').count();
        let (lead, trail) = (p.first() == Some(&b'*'), p.last() == Some(&b'*'));
        match (stars, lead, trail) {
            (0, _, _) => UrlMatcher::Exact,
            (1, false, true) => UrlMatcher::Prefix,
            (1, true, false) => UrlMatcher::Suffix,
            (2, true, true) if p.len() >= 2 => UrlMatcher::Contains,
            _ => UrlMatcher::Glob,
        }
    }

    #[inline]
    fn matches(self, pattern: &str, url: &str) -> bool {
        match self {
            UrlMatcher::Any => true,
            UrlMatcher::Exact => pattern == url,
            UrlMatcher::Prefix => url.starts_with(&pattern[..pattern.len() - 1]),
            UrlMatcher::Suffix => url.ends_with(&pattern[1..]),
            UrlMatcher::Contains => url.contains(&pattern[1..pattern.len() - 1]),
            UrlMatcher::Glob => wildcard_match(pattern, url),
        }
    }
}

impl<T> InterceptState<T> {
    pub fn enable(&mut self, params: EnableParams) -> CdpResult<()> {
        if matches!(&params.patterns, Some(p) if p.is_empty()) && params.handle_auth_requests {
            return Err(CdpError::invalid_params("Can't specify empty patterns with handleAuth set"));
        }
        if let Some(patterns) = &params.patterns {
            if patterns.len() > MAX_PATTERNS || patterns.iter().any(|p| p.url_pattern.len() > MAX_PATTERN_LEN) {
                return Err(CdpError::invalid_params("Too many or too long Fetch patterns"));
            }
        }
        self.patterns = params.patterns.unwrap_or_else(|| {
            vec![RequestPattern { url_pattern: star(), resource_type: None, request_stage: RequestStage::Request }]
        });
        self.matchers = self.patterns.iter().map(|p| UrlMatcher::classify(&p.url_pattern)).collect();
        self.handle_auth_requests = params.handle_auth_requests;
        Ok(())
    }

    /// Disables interception and returns every paused request so the caller
    /// can resume them unmodified (as Chrome does on `Fetch.disable`).
    pub fn disable(&mut self) -> Vec<T> {
        self.patterns.clear();
        self.matchers.clear();
        self.handle_auth_requests = false;
        self.waiting.drain().map(|(_, t)| t).collect()
    }

    pub fn is_enabled(&self) -> bool {
        !self.patterns.is_empty() || self.handle_auth_requests
    }

    pub fn matches(&self, stage: RequestStage, url: &str, resource_type: ResourceType) -> bool {
        let reported = resource_type.fetch_reported();
        self.patterns.iter().zip(&self.matchers).any(|(p, m)| {
            p.request_stage == stage
                && p.resource_type.is_none_or(|rt| rt.fetch_reported() == reported)
                && m.matches(&p.url_pattern, url)
        })
    }

    /// Parks a request and returns its `Fetch` request id (`INT-<n>`), or
    /// gives the request back when [`MAX_PAUSED`] requests already wait.
    pub fn pause(&mut self, request: T) -> Result<String, T> {
        if self.waiting.len() >= MAX_PAUSED {
            return Err(request);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.waiting.insert(id, request);
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(b"INT-");
        crate::msg::write_u64(&mut out, id);
        // SAFETY: ASCII prefix and decimal digits.
        Ok(unsafe { String::from_utf8_unchecked(out) })
    }

    /// Takes the paused request for a continue/fulfill/fail decision.
    pub fn take(&mut self, request_id: &str) -> CdpResult<T> {
        let id = request_id
            .strip_prefix("INT-")
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or_else(|| CdpError::invalid_params("Invalid InterceptionId."))?;
        self.waiting.remove(&id).ok_or_else(|| CdpError::invalid_params("Invalid InterceptionId."))
    }

    /// Inspect a paused decision without consuming it (parameter validation).
    pub fn pending(&self, request_id: &str) -> CdpResult<&T> {
        let id = request_id
            .strip_prefix("INT-")
            .and_then(|n| n.parse::<u64>().ok())
            .ok_or_else(|| CdpError::invalid_params("Invalid InterceptionId."))?;
        self.waiting.get(&id).ok_or_else(|| CdpError::invalid_params("Invalid InterceptionId."))
    }

    /// Park a later authentication challenge under the same issued Fetch id.
    pub fn pause_again(&mut self, request_id: &str, request: T) -> Result<(), T> {
        let Some(id) = request_id.strip_prefix("INT-").and_then(|n| n.parse::<u64>().ok()) else { return Err(request) };
        if id == 0 || id >= self.next_id || self.waiting.contains_key(&id) || self.waiting.len() >= MAX_PAUSED {
            return Err(request);
        }
        self.waiting.insert(id, request);
        Ok(())
    }

    pub fn paused(&self) -> usize {
        self.waiting.len()
    }

    /// Drops paused entries the engine already abandoned (e.g. frame teardown).
    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        let mut keep = keep;
        self.waiting.retain(|_, t| keep(t));
    }
}

/// `RequestPattern.urlPattern`: `*` matches zero or more characters, `?`
/// exactly one, `\` escapes the next character. Backtracks only to the last
/// `*` (no exponential blow-up); worst case O(pattern × url), bounded by
/// [`MAX_PATTERN_LEN`].
pub fn wildcard_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let p = pattern.as_bytes();
    if !p.contains(&b'?') && !p.contains(&b'\\') {
        if let Some(rest) = pattern.strip_prefix('*') {
            if let Some(mid) = rest.strip_suffix('*') {
                if !mid.contains('*') {
                    return value.contains(mid);
                }
            } else if !rest.contains('*') {
                return value.ends_with(rest);
            }
        } else if let Some(prefix) = pattern.strip_suffix('*') {
            if !prefix.contains('*') {
                return value.starts_with(prefix);
            }
        } else if !p.contains(&b'*') {
            return pattern == value;
        }
    }
    let v = value.as_bytes();
    let (mut pi, mut vi) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while vi < v.len() {
        if pi < p.len() {
            match p[pi] {
                b'*' => {
                    pi += 1;
                    star = Some((pi, vi));
                    continue;
                }
                b'?' => {
                    // '?' consumes one UTF-8 character, not one byte.
                    pi += 1;
                    vi += utf8_len(v[vi]);
                    continue;
                }
                c => {
                    let (literal, advance) = if c == b'\\' && pi + 1 < p.len() { (p[pi + 1], 2) } else { (c, 1) };
                    if literal == v[vi] {
                        pi += advance;
                        vi += 1;
                        continue;
                    }
                }
            }
        }
        match star {
            Some((sp, sv)) => {
                // The star absorbs one more whole character and we retry.
                let next = sv + utf8_len(v[sv]);
                pi = sp;
                vi = next;
                star = Some((sp, next));
            }
            None => return false,
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn utf8_len(first: u8) -> usize {
    match first {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    }
}

/// Standard base64 decoding for `Fetch.fulfillRequest` bodies and
/// `postData`. Padding is optional, but when present it must be complete and
/// only at the end.
pub fn base64_decode(input: &str) -> CdpResult<Vec<u8>> {
    use base64::Engine as _;
    let invalid = || CdpError::invalid_params("Invalid base64 data");
    let raw = input.as_bytes();
    let padding = raw.iter().rev().take_while(|&&c| c == b'=').count();
    if padding > 0 && (padding > 2 || raw.len() % 4 != 0) {
        return Err(invalid());
    }
    let bytes = &raw[..raw.len() - padding];
    if bytes.len() % 4 == 1 || (padding > 0 && 4 - bytes.len() % 4 != padding) {
        return Err(invalid());
    }
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(bytes).map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_semantics_match_upstream() {
        assert!(wildcard_match("*", ""));
        assert!(wildcard_match("*", "http://h/a"));
        assert!(wildcard_match("*/api/*", "http://h/api/x?y=1"));
        assert!(!wildcard_match("*/api/*", "http://h/apix"));
        assert!(wildcard_match("http://h/exact", "http://h/exact"));
        assert!(!wildcard_match("http://h/exact", "http://h/exact2"));
        assert!(wildcard_match("*.css", "http://h/a.b.css"));
        assert!(wildcard_match("http://h/?", "http://h/é"));
        assert!(wildcard_match("*?x", "éx"), "a star never splits a character");
        assert!(!wildcard_match("http://h/?", "http://h/"));
        assert!(wildcard_match(r"http://h/\*", "http://h/*"));
        assert!(!wildcard_match(r"http://h/\*", "http://h/x"));
        assert!(wildcard_match("a*b*c", "aXXbYYc"));
        assert!(!wildcard_match("a*b*c", "aXXbYY"));
        // Backtracking only to the last star: no exponential blow-up.
        let long = "a".repeat(10_000);
        assert!(!wildcard_match("*a*a*a*a*a*b", &long));
    }

    #[test]
    fn enable_defaults_and_resource_type_aliasing() {
        let mut s: InterceptState<u32> = InterceptState::default();
        let params: EnableParams = serde_json::from_str(
            r#"{"handleAuthRequests":true,"patterns":[{"urlPattern":"*","requestStage":"Request"}]}"#,
        )
        .unwrap();
        s.enable(params).unwrap();
        assert!(s.matches(RequestStage::Request, "http://h/", ResourceType::Document));
        assert!(!s.matches(RequestStage::Response, "http://h/", ResourceType::Document));

        let params: EnableParams =
            serde_json::from_str(r#"{"patterns":[{"urlPattern":"*/json/*","resourceType":"Fetch"}]}"#).unwrap();
        s.enable(params).unwrap();
        assert!(s.matches(RequestStage::Request, "http://h/json/a", ResourceType::XHR), "Fetch pattern matches XHR");
        assert!(s.matches(RequestStage::Request, "http://h/json/a", ResourceType::EventSource));
        assert!(!s.matches(RequestStage::Request, "http://h/json/a", ResourceType::Script));

        let params: EnableParams = serde_json::from_str("{}").unwrap();
        s.enable(params).unwrap();
        assert!(s.matches(RequestStage::Request, "x", ResourceType::Image), "omitted patterns = everything");

        let params: EnableParams = serde_json::from_str(r#"{"patterns":[],"handleAuthRequests":true}"#).unwrap();
        assert!(s.enable(params).is_err());
        let long = format!(r#"{{"patterns":[{{"urlPattern":"{}"}}]}}"#, "a".repeat(MAX_PATTERN_LEN + 1));
        assert!(s.enable(serde_json::from_str(&long).unwrap()).is_err());
    }

    #[test]
    fn paused_requests_round_trip_and_disable_releases_them() {
        let mut s: InterceptState<&str> = InterceptState::default();
        let a = s.pause("a").unwrap();
        let b = s.pause("b").unwrap();
        assert_eq!(a, "INT-1");
        assert_eq!(s.take(&a).unwrap(), "a");
        assert!(s.take(&a).is_err(), "decision applies once");
        assert!(s.take("REQ-1").is_err());
        assert_eq!(s.disable(), vec!["b"]);
        assert!(s.take(&b).is_err());

        let mut s: InterceptState<usize> = InterceptState::default();
        for i in 0..MAX_PAUSED {
            s.pause(i).unwrap();
        }
        assert_eq!(s.pause(usize::MAX), Err(usize::MAX), "bounded");
    }

    #[test]
    fn base64_round_trips() {
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zm8").unwrap(), b"fo");
        assert_eq!(base64_decode("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(base64_decode("eyJhIjoxfQ==").unwrap(), br#"{"a":1}"#);
        assert!(base64_decode("Z").is_err());
        assert!(base64_decode("Zm9v!").is_err());
        for bad in ["=", "==", "Zg=====", "Zg===", "Zg=", "Zm8==", "Z===", "Zg==Zg=="] {
            assert!(base64_decode(bad).is_err(), "{bad}");
        }
        assert_eq!(base64_decode("Zm8=").unwrap(), b"fo");
    }
}
