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
#[repr(u8)]
pub enum ResourceType {
    Document = 0,
    Stylesheet = 1,
    Image = 2,
    Media = 3,
    Font = 4,
    Script = 5,
    TextTrack = 6,
    XHR = 7,
    Fetch = 8,
    Prefetch = 9,
    EventSource = 10,
    WebSocket = 11,
    Manifest = 12,
    SignedExchange = 13,
    Ping = 14,
    CSPViolationReport = 15,
    Preflight = 16,
    FedCM = 17,
    Other = 18,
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

    #[inline]
    fn index(self) -> usize {
        self.fetch_reported() as usize
    }

    const COUNT: usize = 19;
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

/// Pre-compiled URL pattern so `InterceptState::matches` never re-scans
/// pattern syntax or falls back to byte-by-byte backtracking on multi-`*` globs.
enum CompiledUrl {
    Any,
    Exact(String),
    Prefix(String),
    Suffix(String),
    Contains(String),
    PrefixSuffix(String, String),
    /// `prefix * mid[0] * mid[1] * ... * suffix` with no `?` or `\`.
    MultiStar {
        prefix: String,
        middles: Vec<String>,
        suffix: String,
    },
    /// General glob containing `?` or `\`.
    Glob(String),
}

impl CompiledUrl {
    fn compile(pattern: &str) -> Self {
        if pattern == "*" {
            return CompiledUrl::Any;
        }
        let b = pattern.as_bytes();
        if b.contains(&b'?') || b.contains(&b'\\') {
            return CompiledUrl::Glob(pattern.to_owned());
        }
        let mut parts = pattern.split('*');
        let first = parts.next().unwrap_or("");
        let Some(second) = parts.next() else {
            return CompiledUrl::Exact(pattern.to_owned());
        };
        let rest: Vec<&str> = parts.collect();
        if rest.is_empty() {
            // Single `*`: `first * second`
            return match (first.is_empty(), second.is_empty()) {
                (true, true) => CompiledUrl::Any,
                (false, true) => CompiledUrl::Prefix(first.to_owned()),
                (true, false) => CompiledUrl::Suffix(second.to_owned()),
                (false, false) => CompiledUrl::PrefixSuffix(first.to_owned(), second.to_owned()),
            };
        }
        // Multiple `*`s. Collect non-empty middle literals between prefix and suffix.
        let mut all = Vec::with_capacity(2 + rest.len());
        all.push(first);
        all.push(second);
        all.extend_from_slice(&rest);
        let prefix = all[0];
        let suffix = *all.last().expect("at least 3 parts");
        let middles: Vec<String> = all[1..all.len() - 1]
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| (*s).to_owned())
            .collect();
        if prefix.is_empty() && suffix.is_empty() {
            match middles.len() {
                0 => return CompiledUrl::Any,
                1 => return CompiledUrl::Contains(middles.into_iter().next().unwrap()),
                _ => {}
            }
        }
        if middles.is_empty() {
            return match (prefix.is_empty(), suffix.is_empty()) {
                (true, true) => CompiledUrl::Any,
                (false, true) => CompiledUrl::Prefix(prefix.to_owned()),
                (true, false) => CompiledUrl::Suffix(suffix.to_owned()),
                (false, false) => CompiledUrl::PrefixSuffix(prefix.to_owned(), suffix.to_owned()),
            };
        }
        CompiledUrl::MultiStar { prefix: prefix.to_owned(), middles, suffix: suffix.to_owned() }
    }

    #[inline]
    fn matches(&self, url: &str) -> bool {
        match self {
            CompiledUrl::Any => true,
            CompiledUrl::Exact(s) => url == s,
            CompiledUrl::Prefix(p) => url.starts_with(p.as_str()),
            CompiledUrl::Suffix(s) => url.ends_with(s.as_str()),
            CompiledUrl::Contains(m) => find_bytes(url.as_bytes(), m.as_bytes()).is_some(),
            CompiledUrl::PrefixSuffix(p, s) => {
                url.len() >= p.len() + s.len() && url.starts_with(p.as_str()) && url.ends_with(s.as_str())
            }
            CompiledUrl::MultiStar { prefix, middles, suffix } => {
                if url.len() < prefix.len() + suffix.len()
                    || (!prefix.is_empty() && !url.starts_with(prefix.as_str()))
                    || (!suffix.is_empty() && !url.ends_with(suffix.as_str()))
                {
                    return false;
                }
                let mut rest = &url.as_bytes()[prefix.len()..url.len() - suffix.len()];
                for mid in middles {
                    let Some(pos) = find_bytes(rest, mid.as_bytes()) else {
                        return false;
                    };
                    rest = &rest[pos + mid.len()..];
                }
                true
            }
            CompiledUrl::Glob(pat) => wildcard_match(pat, url),
        }
    }

    /// Calls `f` with every required literal byte slice of this pattern.
    fn for_each_literal(&self, mut f: impl FnMut(&[u8])) {
        match self {
            CompiledUrl::Any => {}
            CompiledUrl::Exact(s) | CompiledUrl::Prefix(s) | CompiledUrl::Suffix(s) | CompiledUrl::Contains(s) => {
                f(s.as_bytes());
            }
            CompiledUrl::PrefixSuffix(p, s) => {
                f(p.as_bytes());
                f(s.as_bytes());
            }
            CompiledUrl::MultiStar { prefix, middles, suffix } => {
                if !prefix.is_empty() {
                    f(prefix.as_bytes());
                }
                for m in middles {
                    f(m.as_bytes());
                }
                if !suffix.is_empty() {
                    f(suffix.as_bytes());
                }
            }
            CompiledUrl::Glob(pat) => {
                let p = pat.as_bytes();
                let mut run = Vec::new();
                let mut i = 0;
                while i < p.len() {
                    match p[i] {
                        b'*' | b'?' => {
                            if !run.is_empty() {
                                f(&run);
                                run.clear();
                            }
                            i += 1;
                        }
                        b'\\' if i + 1 < p.len() => {
                            run.push(p[i + 1]);
                            i += 2;
                        }
                        c => {
                            run.push(c);
                            i += 1;
                        }
                    }
                }
                if !run.is_empty() {
                    f(&run);
                }
            }
        }
    }
}

#[inline]
fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if n == 1 {
        let b0 = needle[0];
        return haystack.iter().position(|&b| b == b0);
    }
    if haystack.len() < n {
        return None;
    }
    if n > 16 && haystack.len() > 256 {
        // SAFETY: both slices originate from valid UTF-8 `&str`s (`url` and `mid`).
        let h_str = unsafe { std::str::from_utf8_unchecked(haystack) };
        let n_str = unsafe { std::str::from_utf8_unchecked(needle) };
        return h_str.find(n_str);
    }
    let first = needle[0];
    let last = needle[n - 1];
    let end = haystack.len() - n;
    let mut i = 0;
    while i <= end {
        if haystack[i] == first && haystack[i + n - 1] == last && haystack[i + 1..i + n - 1] == needle[1..n - 1] {
            return Some(i);
        }
        i += 1;
    }
    None
}

const ANCHOR_BUCKETS: usize = 512;

#[inline(always)]
fn anchor_hash3(b0: u8, b1: u8, b2: u8) -> usize {
    let w = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
    (w.wrapping_mul(0x9E37_79B1) >> 23) as usize
}

/// Single-pass 3-byte anchor filter over up to `MAX_PATTERNS` (64) patterns.
/// Each pattern picks its rarest 3-byte window among its required literals;
/// patterns without any 3-byte literal sit in `always_check`.
struct AnchorFilter {
    table: [u64; ANCHOR_BUCKETS],
    always_check: u64,
}

impl AnchorFilter {
    fn build(patterns: &[CompiledPattern]) -> Self {
        let mut freq = [0u8; ANCHOR_BUCKETS];
        // First pass: count distinct patterns per 3-byte hash bucket.
        for p in patterns {
            let mut seen = [0u64; ANCHOR_BUCKETS / 64];
            p.url.for_each_literal(|lit| {
                for w in lit.windows(3) {
                    let h = anchor_hash3(w[0], w[1], w[2]);
                    let word = h >> 6;
                    let bit = 1u64 << (h & 63);
                    if (seen[word] & bit) == 0 {
                        seen[word] |= bit;
                        freq[h] = freq[h].saturating_add(1);
                    }
                }
            });
        }

        let mut table = [0u64; ANCHOR_BUCKETS];
        let mut always_check = 0u64;
        // Second pass: assign each pattern to its least-frequent 3-byte bucket.
        for (idx, p) in patterns.iter().enumerate() {
            let bit = 1u64 << idx;
            let mut best: Option<(u8, usize)> = None;
            p.url.for_each_literal(|lit| {
                for w in lit.windows(3) {
                    let h = anchor_hash3(w[0], w[1], w[2]);
                    let f = freq[h];
                    if best.is_none_or(|(bf, _)| f < bf) {
                        best = Some((f, h));
                    }
                }
            });
            match best {
                Some((_, h)) => table[h] |= bit,
                None => always_check |= bit,
            }
        }
        Self { table, always_check }
    }

    #[inline]
    fn filter(&self, bytes: &[u8]) -> u64 {
        let mut hit = self.always_check;
        if bytes.len() >= 3 {
            let mut w = (u32::from(bytes[0]) << 8) | u32::from(bytes[1]);
            for &b in &bytes[2..] {
                w = ((w << 8) | u32::from(b)) & 0xFF_FFFF;
                let h = (w.wrapping_mul(0x9E37_79B1) >> 23) as usize;
                // SAFETY: `h` is a 9-bit value (`0..512`).
                hit |= unsafe { *self.table.get_unchecked(h) };
            }
        }
        hit
    }
}

struct CompiledPattern {
    url: CompiledUrl,
}

#[derive(Default)]
struct StageTable {
    patterns: Vec<CompiledPattern>,
    type_masks: [u64; ResourceType::COUNT],
    any_mask: u64,
    anchor_filter: Option<Box<AnchorFilter>>,
}

impl StageTable {
    fn clear(&mut self) {
        self.patterns.clear();
        self.type_masks = [0; ResourceType::COUNT];
        self.any_mask = 0;
        self.anchor_filter = None;
    }

    fn push(&mut self, p: &RequestPattern) {
        let idx = self.patterns.len();
        debug_assert!(idx < MAX_PATTERNS);
        let bit = 1u64 << idx;
        match p.resource_type {
            Some(rt) => self.type_masks[rt.index()] |= bit,
            None => {
                for m in &mut self.type_masks {
                    *m |= bit;
                }
            }
        }
        let url = CompiledUrl::compile(&p.url_pattern);
        if matches!(url, CompiledUrl::Any) {
            self.any_mask |= bit;
        }
        self.patterns.push(CompiledPattern { url });
    }

    fn finalize(&mut self) {
        if self.patterns.len() >= 4 {
            self.anchor_filter = Some(Box::new(AnchorFilter::build(&self.patterns)));
        } else {
            self.anchor_filter = None;
        }
    }

    #[inline]
    fn matches(&self, url: &str, type_idx: usize) -> bool {
        let mut candidates = self.type_masks[type_idx];
        if candidates == 0 {
            return false;
        }
        if (candidates & self.any_mask) != 0 {
            return true;
        }
        if let Some(filter) = &self.anchor_filter {
            candidates &= filter.filter(url.as_bytes());
            if candidates == 0 {
                return false;
            }
        }
        while candidates != 0 {
            let idx = candidates.trailing_zeros() as usize;
            candidates &= candidates - 1;
            if self.patterns[idx].url.matches(url) {
                return true;
            }
        }
        false
    }
}

/// Interception state for the session that enabled `Fetch`.
pub struct InterceptState<T> {
    request_stage: StageTable,
    response_stage: StageTable,
    pub handle_auth_requests: bool,
    waiting: FastMap<u64, T>,
    next_id: u64,
}

impl<T> Default for InterceptState<T> {
    fn default() -> Self {
        Self {
            request_stage: StageTable::default(),
            response_stage: StageTable::default(),
            handle_auth_requests: false,
            waiting: FastMap::default(),
            next_id: 1,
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
        self.request_stage.clear();
        self.response_stage.clear();
        match params.patterns {
            Some(patterns) => {
                for p in &patterns {
                    match p.request_stage {
                        RequestStage::Request => self.request_stage.push(p),
                        RequestStage::Response => self.response_stage.push(p),
                    }
                }
            }
            None => {
                self.request_stage.push(&RequestPattern {
                    url_pattern: star(),
                    resource_type: None,
                    request_stage: RequestStage::Request,
                });
            }
        }
        self.request_stage.finalize();
        self.response_stage.finalize();
        self.handle_auth_requests = params.handle_auth_requests;
        Ok(())
    }

    /// Disables interception and returns every paused request so the caller
    /// can resume them unmodified (as Chrome does on `Fetch.disable`).
    pub fn disable(&mut self) -> Vec<T> {
        self.request_stage.clear();
        self.response_stage.clear();
        self.handle_auth_requests = false;
        self.waiting.drain().map(|(_, t)| t).collect()
    }

    pub fn is_enabled(&self) -> bool {
        !self.request_stage.patterns.is_empty() || !self.response_stage.patterns.is_empty() || self.handle_auth_requests
    }

    #[inline]
    pub fn matches(&self, stage: RequestStage, url: &str, resource_type: ResourceType) -> bool {
        let idx = resource_type.index();
        match stage {
            RequestStage::Request => self.request_stage.matches(url, idx),
            RequestStage::Response => self.response_stage.matches(url, idx),
        }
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

    #[test]
    fn multi_pattern_anchor_filter_matches_all_variants() {
        let mut s: InterceptState<u32> = InterceptState::default();
        let mut patterns = Vec::new();
        for i in 0..32 {
            patterns.push(format!(
                r#"{{"urlPattern":"https://*.cdn{i}.example.com/assets/*/v*/*.js","resourceType":"Script"}}"#
            ));
        }
        // Include glob with ?, escaped \*, exact, short (<3 byte) literal, and Fetch->XHR alias.
        patterns.push(r#"{"urlPattern":"https://exact.test/path","resourceType":"Document"}"#.into());
        patterns.push(r#"{"urlPattern":"https://glob.test/a?c/\\*","resourceType":"Fetch"}"#.into());
        patterns.push(r#"{"urlPattern":"*z*","resourceType":"Image"}"#.into());
        let json = format!(r#"{{"patterns":[{}]}}"#, patterns.join(","));
        s.enable(serde_json::from_str(&json).unwrap()).unwrap();

        assert!(s.matches(RequestStage::Request, "https://a.cdn0.example.com/assets/app/v1/main.js", ResourceType::Script));
        assert!(s.matches(RequestStage::Request, "https://a.cdn31.example.com/assets/app/v2/main.js", ResourceType::Script));
        assert!(!s.matches(RequestStage::Request, "https://a.cdn99.example.com/assets/app/v2/main.js", ResourceType::Script));
        assert!(!s.matches(RequestStage::Request, "https://a.cdn0.example.com/assets/app/v1/main.js", ResourceType::Image));
        assert!(s.matches(RequestStage::Request, "https://exact.test/path", ResourceType::Document));
        assert!(!s.matches(RequestStage::Request, "https://exact.test/path2", ResourceType::Document));
        assert!(!s.matches(RequestStage::Request, "https://glob.test/aé c/*", ResourceType::XHR));
        assert!(s.matches(RequestStage::Request, "https://glob.test/aéc/*", ResourceType::XHR));
        assert!(s.matches(RequestStage::Request, "https://glob.test/abc/*", ResourceType::EventSource));
        assert!(s.matches(RequestStage::Request, "z", ResourceType::Image));
        assert!(!s.matches(RequestStage::Request, "y", ResourceType::Image));
    }
}
