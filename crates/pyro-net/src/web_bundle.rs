//! WebBundle v2 (`b2`) parser, `<script type="webbundle">` rule parser, and per-document
//! subresource bundle store.
//!
//! Reference:
//! - Web Bundles binary format (`b2`): <https://wpack-wg.github.io/bundled-responses/draft-ietf-wpack-bundled-responses.html>
//! - Subresource loading with Web Bundles: <https://github.com/WICG/webpackage/blob/main/explainers/subresource-loading.md>

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use tokio::sync::watch;
use url::Url;

use crate::Credentials;

/// WebBundle v2 magic bytes: UTF-8 encoding of `"🌐📦"`.
const MAGIC: &[u8] = "🌐📦".as_bytes();
/// WebBundle v2 version bytes.
const VERSION_B2: &[u8] = b"b2\0\0";

/// One HTTP exchange decoded from a WebBundle's `responses` section.
#[derive(Clone, Debug)]
pub struct BundleResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// A parsed WebBundle v2 file: map from resolved URL (without fragment) to its response.
#[derive(Clone, Debug)]
pub struct ParsedBundle {
    pub responses: HashMap<String, BundleResponse>,
}

/// Error returned when parsing a `<script type="webbundle">` JSON rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleError {
    /// Invalid JSON syntax -> reported as `SyntaxError` on `window`.
    Syntax(String),
    /// Valid JSON, invalid rule shape/types -> reported as `TypeError` on `window`.
    Type(String),
}

/// A parsed `<script type="webbundle">` rule.
#[derive(Clone, Debug)]
pub struct WebBundleRule {
    pub source: Url,
    pub credentials: Credentials,
    pub resources: Vec<Url>,
    pub scopes: Vec<Url>,
}

impl WebBundleRule {
    /// Whether `url` is matched by this rule's `resources` or `scopes` and satisfies
    /// the WebBundle path/origin restriction.
    pub fn matches(&self, url: &Url) -> bool {
        if !passes_path_restriction(&self.source, url) {
            return false;
        }
        let target = strip_fragment(url);
        if self.resources.iter().any(|r| strip_fragment(r) == target) {
            return true;
        }
        self.scopes.iter().any(|s| target.starts_with(strip_fragment(s)))
    }
}

/// Strips any `#fragment` from `url`'s serialization.
fn strip_fragment(url: &Url) -> &str {
    let s = url.as_str();
    match s.find('#') {
        Some(idx) => &s[..idx],
        None => s,
    }
}

/// Path & origin restriction for HTTP(S) subresources loaded from a WebBundle:
/// - `uuid-in-package:` and `urn:` URLs are exempt (they carry their own unique identity).
/// - `http:` / `https:` URLs must be same-origin with `bundle_url` and their path must start
///   with `bundle_url`'s directory path (up to and including its last `/`).
pub fn passes_path_restriction(bundle_url: &Url, target_url: &Url) -> bool {
    match target_url.scheme() {
        "uuid-in-package" | "urn" => true,
        "http" | "https" => {
            if target_url.origin() != bundle_url.origin() {
                return false;
            }
            let bundle_path = bundle_url.path();
            let dir = match bundle_path.rfind('/') {
                Some(idx) => &bundle_path[..=idx],
                None => "/",
            };
            target_url.path().starts_with(dir)
        }
        _ => false,
    }
}

/// Parses a `<script type="webbundle">` JSON rule against `document_base`.
///
/// `source` is resolved against `document_base`; `resources` and `scopes` are resolved
/// against the resolved `source` URL.
pub fn parse_rule(json_text: &str, document_base: &Url) -> Result<WebBundleRule, RuleError> {
    let value: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| RuleError::Syntax(format!("Invalid webbundle JSON: {e}")))?;
    let Some(obj) = value.as_object() else {
        return Err(RuleError::Type("WebBundle rule must be a JSON object.".into()));
    };

    let Some(source_val) = obj.get("source") else {
        return Err(RuleError::Type("WebBundle rule is missing required 'source' property.".into()));
    };
    let Some(source_str) = source_val.as_str() else {
        return Err(RuleError::Type("WebBundle rule 'source' must be a string.".into()));
    };
    let source = document_base
        .join(source_str)
        .map_err(|e| RuleError::Type(format!("WebBundle rule 'source' is not a valid URL: {e}")))?;

    let credentials = match obj.get("credentials") {
        None => Credentials::SameOrigin,
        Some(v) => match v.as_str() {
            Some("omit") => Credentials::Omit,
            Some("same-origin") => Credentials::SameOrigin,
            Some("include") => Credentials::Include,
            _ => {
                return Err(RuleError::Type(
                    "WebBundle rule 'credentials' must be 'omit', 'same-origin', or 'include'.".into(),
                ));
            }
        },
    };

    let mut resources = Vec::new();
    if let Some(res_val) = obj.get("resources") {
        let Some(arr) = res_val.as_array() else {
            return Err(RuleError::Type("WebBundle rule 'resources' must be an array of strings.".into()));
        };
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(RuleError::Type("WebBundle rule 'resources' entries must be strings.".into()));
            };
            if let Ok(u) = source.join(s) {
                resources.push(u);
            }
        }
    }

    let mut scopes = Vec::new();
    if let Some(scopes_val) = obj.get("scopes") {
        let Some(arr) = scopes_val.as_array() else {
            return Err(RuleError::Type("WebBundle rule 'scopes' must be an array of strings.".into()));
        };
        for item in arr {
            let Some(s) = item.as_str() else {
                return Err(RuleError::Type("WebBundle rule 'scopes' entries must be strings.".into()));
            };
            if let Ok(u) = source.join(s) {
                scopes.push(u);
            }
        }
    }

    Ok(WebBundleRule { source, credentials, resources, scopes })
}

// ---------------------------------------------------------------------------
// Minimal deterministic CBOR reader for WebBundle v2
// ---------------------------------------------------------------------------

struct CborCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CborCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).ok_or_else(|| "CBOR offset overflow".to_owned())?;
        if end > self.data.len() {
            return Err("unexpected end of CBOR data".to_owned());
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_head(&mut self) -> Result<(u8, u64), String> {
        let b = self.take(1)?[0];
        let major = b >> 5;
        let ai = b & 0x1f;
        let val = match ai {
            0..=23 => u64::from(ai),
            24 => u64::from(self.take(1)?[0]),
            25 => u64::from(u16::from_be_bytes(self.take(2)?.try_into().unwrap())),
            26 => u64::from(u32::from_be_bytes(self.take(4)?.try_into().unwrap())),
            27 => u64::from_be_bytes(self.take(8)?.try_into().unwrap()),
            _ => return Err(format!("unsupported CBOR additional info {ai}")),
        };
        Ok((major, val))
    }

    fn read_uint(&mut self) -> Result<u64, String> {
        let (major, val) = self.read_head()?;
        if major != 0 {
            return Err(format!("expected CBOR uint (major 0), got {major}"));
        }
        Ok(val)
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], String> {
        let (major, len) = self.read_head()?;
        if major != 2 {
            return Err(format!("expected CBOR byte string (major 2), got {major}"));
        }
        let len = usize::try_from(len).map_err(|_| "CBOR byte string too large".to_owned())?;
        self.take(len)
    }

    fn read_text(&mut self) -> Result<&'a str, String> {
        let (major, len) = self.read_head()?;
        if major != 3 {
            return Err(format!("expected CBOR text string (major 3), got {major}"));
        }
        let len = usize::try_from(len).map_err(|_| "CBOR text string too large".to_owned())?;
        let slice = self.take(len)?;
        std::str::from_utf8(slice).map_err(|e| format!("invalid UTF-8 in CBOR text string: {e}"))
    }

    fn read_array_len(&mut self) -> Result<usize, String> {
        let (major, len) = self.read_head()?;
        if major != 4 {
            return Err(format!("expected CBOR array (major 4), got {major}"));
        }
        usize::try_from(len).map_err(|_| "CBOR array too large".to_owned())
    }

    fn read_map_len(&mut self) -> Result<usize, String> {
        let (major, len) = self.read_head()?;
        if major != 5 {
            return Err(format!("expected CBOR map (major 5), got {major}"));
        }
        usize::try_from(len).map_err(|_| "CBOR map too large".to_owned())
    }
}

/// Parses a WebBundle v2 (`b2`) binary payload, resolving relative index URLs against `bundle_url`.
pub fn parse_web_bundle(bytes: &[u8], bundle_url: &Url) -> Result<ParsedBundle, String> {
    let mut cur = CborCursor::new(bytes);

    let outer_len = cur.read_array_len()?;
    if outer_len != 5 {
        return Err(format!("expected 5-element top-level WebBundle array, got {outer_len}"));
    }

    let magic = cur.read_bytes()?;
    if magic != MAGIC {
        return Err("invalid WebBundle magic bytes".to_owned());
    }

    let version = cur.read_bytes()?;
    if version != VERSION_B2 {
        return Err(format!("unsupported WebBundle version: {version:?}"));
    }

    // Section lengths: bstr containing CBOR array of alternating (section-name: tstr, length: uint).
    let section_lengths_bytes = cur.read_bytes()?;
    let mut sl_cur = CborCursor::new(section_lengths_bytes);
    let sl_arr_len = sl_cur.read_array_len()?;
    if sl_arr_len % 2 != 0 {
        return Err("WebBundle section-lengths array must have even length".to_owned());
    }
    let section_count = sl_arr_len / 2;
    let mut section_defs = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        let name = sl_cur.read_text()?;
        let len = usize::try_from(sl_cur.read_uint()?).map_err(|_| "section length overflow".to_owned())?;
        section_defs.push((name, len));
    }

    // Sections: CBOR array of `section_count` items, each taking its declared byte length.
    let actual_sections = cur.read_array_len()?;
    if actual_sections != section_count {
        return Err(format!(
            "WebBundle sections array length ({actual_sections}) does not match section-lengths ({section_count})"
        ));
    }

    let mut index_bytes: Option<&[u8]> = None;
    let mut responses_bytes: Option<&[u8]> = None;
    let mut critical_bytes: Option<&[u8]> = None;

    for (name, len) in section_defs {
        let slice = cur.take(len)?;
        match name {
            "index" => index_bytes = Some(slice),
            "responses" => responses_bytes = Some(slice),
            "critical" => critical_bytes = Some(slice),
            _ => {}
        }
    }

    // Trailing 8-byte length field.
    let trailing_len = cur.read_bytes()?;
    if trailing_len.len() != 8 {
        return Err("WebBundle trailing length must be 8 bytes".to_owned());
    }
    let declared_len = u64::from_be_bytes(trailing_len.try_into().unwrap());
    if declared_len != bytes.len() as u64 {
        return Err(format!(
            "WebBundle trailing length ({declared_len}) does not match actual length ({})",
            bytes.len()
        ));
    }

    // Check critical sections if present.
    if let Some(crit) = critical_bytes {
        let mut crit_cur = CborCursor::new(crit);
        let n = crit_cur.read_array_len()?;
        for _ in 0..n {
            let name = crit_cur.read_text()?;
            if !matches!(name, "index" | "responses" | "critical" | "primary") {
                return Err(format!("unsupported critical WebBundle section: {name}"));
            }
        }
    }

    let index_bytes = index_bytes.ok_or_else(|| "WebBundle missing 'index' section".to_owned())?;
    let responses_bytes = responses_bytes.ok_or_else(|| "WebBundle missing 'responses' section".to_owned())?;

    // Parse index map: { tstr(url) => [uint(offset), uint(length)] }
    let mut idx_cur = CborCursor::new(index_bytes);
    let entry_count = idx_cur.read_map_len()?;
    let mut responses = HashMap::with_capacity(entry_count);

    for _ in 0..entry_count {
        let raw_url = idx_cur.read_text()?;
        let loc_len = idx_cur.read_array_len()?;
        if loc_len != 2 {
            return Err(format!("WebBundle index location must have 2 elements, got {loc_len}"));
        }
        let offset = usize::try_from(idx_cur.read_uint()?).map_err(|_| "response offset overflow".to_owned())?;
        let length = usize::try_from(idx_cur.read_uint()?).map_err(|_| "response length overflow".to_owned())?;

        let end = offset.checked_add(length).ok_or_else(|| "response range overflow".to_owned())?;
        if end > responses_bytes.len() {
            return Err("WebBundle response slice out of bounds".to_owned());
        }
        let resp_slice = &responses_bytes[offset..end];
        let exchange = parse_exchange(resp_slice)?;

        if let Ok(resolved) = bundle_url.join(raw_url) {
            responses.insert(strip_fragment(&resolved).to_owned(), exchange);
        }
    }

    Ok(ParsedBundle { responses })
}

fn parse_exchange(slice: &[u8]) -> Result<BundleResponse, String> {
    let mut cur = CborCursor::new(slice);
    let arr_len = cur.read_array_len()?;
    if arr_len != 2 {
        return Err(format!("WebBundle response must be a 2-element array, got {arr_len}"));
    }
    let headers_cbor = cur.read_bytes()?;
    let body_bytes = cur.read_bytes()?;

    let mut hcur = CborCursor::new(headers_cbor);
    let hcount = hcur.read_map_len()?;
    let mut status: Option<StatusCode> = None;
    let mut headers = HeaderMap::new();

    for _ in 0..hcount {
        let name_bytes = hcur.read_bytes()?;
        let value_bytes = hcur.read_bytes()?;
        if name_bytes == b":status" {
            let s = std::str::from_utf8(value_bytes).map_err(|_| "invalid :status UTF-8".to_owned())?;
            let code: u16 = s.parse().map_err(|_| format!("invalid :status code: {s}"))?;
            status = Some(StatusCode::from_u16(code).map_err(|_| format!("invalid HTTP status: {code}"))?);
        } else if !name_bytes.starts_with(b":") {
            if let (Ok(name), Ok(val)) = (HeaderName::from_bytes(name_bytes), HeaderValue::from_bytes(value_bytes)) {
                headers.append(name, val);
            }
        }
    }

    let status = status.ok_or_else(|| "WebBundle response missing :status header".to_owned())?;
    Ok(BundleResponse { status, headers, body: Bytes::copy_from_slice(body_bytes) })
}

// ---------------------------------------------------------------------------
// Per-document WebBundle store (shared between loader/browser and pyro-net)
// ---------------------------------------------------------------------------

enum BundleState {
    Loading,
    Loaded(Arc<ParsedBundle>),
    Failed(String),
}

struct BundleEntry {
    id: u64,
    rule: WebBundleRule,
    state: BundleState,
    done_tx: watch::Sender<bool>,
}

/// Per-document registry of active `<script type="webbundle">` elements and their bundles.
///
/// Attached to `RequestDefaults` so `pyro-net` can intercept matching subresource requests
/// (from both `fetch()` and DOM resource loads), awaiting in-flight bundle fetches if needed.
#[derive(Default)]
pub struct WebBundleStore {
    entries: Mutex<Vec<BundleEntry>>,
}

impl std::fmt::Debug for WebBundleStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.entries.lock().map(|e| e.len()).unwrap_or(0);
        f.debug_struct("WebBundleStore").field("entries", &len).finish()
    }
}

impl WebBundleStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new `<script type="webbundle">` rule in the `Loading` state.
    /// Idempotent if `id` is already registered (e.g. synchronously on DOM insertion).
    pub fn register(&self, id: u64, rule: WebBundleRule) {
        let mut entries = self.entries.lock().unwrap();
        if entries.iter().any(|e| e.id == id) {
            return;
        }
        let (done_tx, _) = watch::channel(false);
        entries.push(BundleEntry {
            id,
            rule,
            state: BundleState::Loading,
            done_tx,
        });
    }

    /// Completes a previously registered bundle fetch with either a parsed bundle or an error.
    pub fn finish(&self, id: u64, result: Result<ParsedBundle, String>) {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.iter_mut().find(|e| e.id == id) else { return };
        entry.state = match result {
            Ok(parsed) => BundleState::Loaded(Arc::new(parsed)),
            Err(err) => BundleState::Failed(err),
        };
        let _ = entry.done_tx.send(true);
    }

    /// Removes a `<script type="webbundle">` entry when its element is disconnected.
    pub fn remove(&self, id: u64) {
        let mut entries = self.entries.lock().unwrap();
        let Some(pos) = entries.iter().position(|e| e.id == id) else { return };
        let entry = entries.remove(pos);
        let _ = entry.done_tx.send(true);
    }

    /// Returns the ID of the winning active rule matching `url` at request creation time.
    ///
    /// Pairing this with [`WebBundleStore::resolve_pinned`] guarantees that removing a matching
    /// `<script type="webbundle">` before or during the async fetch rejects the request instead
    /// of falling through to the network.
    pub fn pin(&self, url: &Url) -> Option<u64> {
        let entries = self.entries.lock().unwrap();
        entries.iter().rev().find(|e| e.rule.matches(url)).map(|e| e.id)
    }

    /// Synchronous check whether any active rule matches `url` (used to bypass Service Workers).
    pub fn matches_any(&self, url: &Url) -> bool {
        let entries = self.entries.lock().unwrap();
        entries.iter().any(|e| e.rule.matches(url))
    }

    /// Resolves `url` against the document's active WebBundle rules.
    ///
    /// - Returns `None` if no active rule matches `url` (caller should use normal network).
    /// - If a matching bundle is still loading, awaits its completion (or removal).
    /// - Returns `Some(Ok(response))` if found in the bundle, or `Some(Err(reason))` if the
    ///   bundle failed to load or did not contain `url`.
    pub async fn resolve(&self, url: &Url) -> Option<Result<BundleResponse, String>> {
        self.resolve_pinned(url, None).await
    }

    /// Resolves `url`, failing immediately if a previously pinned rule (`pin`) was removed.
    pub async fn resolve_pinned(&self, url: &Url, pin: Option<u64>) -> Option<Result<BundleResponse, String>> {
        let key = strip_fragment(url).to_owned();
        loop {
            let mut rx = {
                let entries = self.entries.lock().unwrap();
                let entry = match pin {
                    Some(pin_id) => match entries.iter().find(|e| e.id == pin_id) {
                        Some(entry) => entry,
                        None => return Some(Err("WebBundle element was removed".into())),
                    },
                    None => entries.iter().rev().find(|e| e.rule.matches(url))?,
                };
                match &entry.state {
                    BundleState::Loaded(parsed) => {
                        return Some(
                            parsed
                                .responses
                                .get(&key)
                                .cloned()
                                .ok_or_else(|| format!("resource {key} not found in WebBundle")),
                        );
                    }
                    BundleState::Failed(err) => {
                        return Some(Err(err.clone()));
                    }
                    BundleState::Loading => entry.done_tx.subscribe(),
                }
            };
            let _ = rx.wait_for(|&done| done).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rule_valid_and_errors() {
        let base = Url::parse("https://example.com/sub/page.html").unwrap();
        assert!(matches!(parse_rule("not json", &base), Err(RuleError::Syntax(_))));
        assert!(matches!(parse_rule(r#"{"resources": []}"#, &base), Err(RuleError::Type(_))));
        assert!(matches!(
            parse_rule(r#"{"source": "../a.wbn", "credentials": "bogus"}"#, &base),
            Err(RuleError::Type(_))
        ));

        let rule = parse_rule(
            r#"{"source": "../wbn/a.wbn", "scopes": ["dir/"], "resources": ["foo.js"], "credentials": "include"}"#,
            &base,
        )
        .unwrap();
        assert_eq!(rule.source.as_str(), "https://example.com/wbn/a.wbn");
        assert_eq!(rule.credentials, Credentials::Include);
        assert_eq!(rule.scopes[0].as_str(), "https://example.com/wbn/dir/");
        assert_eq!(rule.resources[0].as_str(), "https://example.com/wbn/foo.js");
        assert!(rule.matches(&Url::parse("https://example.com/wbn/dir/sub.js").unwrap()));
        assert!(rule.matches(&Url::parse("https://example.com/wbn/foo.js").unwrap()));
        assert!(!rule.matches(&Url::parse("https://example.com/other/foo.js").unwrap()));
    }

    #[test]
    fn path_restriction_rules() {
        let bundle = Url::parse("https://example.com/a/b/test.wbn").unwrap();
        assert!(passes_path_restriction(&bundle, &Url::parse("https://example.com/a/b/sub.js").unwrap()));
        assert!(passes_path_restriction(&bundle, &Url::parse("https://example.com/a/b/c/sub.js").unwrap()));
        assert!(!passes_path_restriction(&bundle, &Url::parse("https://example.com/a/sub.js").unwrap()));
        assert!(!passes_path_restriction(&bundle, &Url::parse("https://other.com/a/b/sub.js").unwrap()));
        assert!(passes_path_restriction(
            &bundle,
            &Url::parse("uuid-in-package:020111b3-437a-4c5c-ae07-adb6bbffb720").unwrap()
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resolve_pinned_fails_when_removed() {
        let store = WebBundleStore::new();
        let base = Url::parse("https://example.com/page.html").unwrap();
        let rule = parse_rule(r#"{"source": "/b.wbn", "resources": ["/sub.js"]}"#, &base).unwrap();
        let sub = Url::parse("https://example.com/sub.js").unwrap();
        store.register(42, rule);
        let pin = store.pin(&sub);
        assert_eq!(pin, Some(42));
        store.remove(42);
        let res = store.resolve_pinned(&sub, pin).await;
        assert!(matches!(res, Some(Err(msg)) if msg.contains("removed")));
        assert!(store.resolve_pinned(&sub, None).await.is_none());
    }
}
