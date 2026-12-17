//! Client Hints (WICG Client Hints Infrastructure, UA Client Hints), the part the network layer owns.
//!
//! - The low-entropy UA hints (`Sec-CH-UA`, `-Mobile`, `-Platform`) go to every potentially
//!   trustworthy request of a browser whose user agent is not overridden (an override without
//!   metadata sends none, as Chrome; one with metadata brings its own, see `RequestDefaults`).
//! - `Accept-CH` on a top-level document response (a redirect's included) replaces the hints the
//!   response's origin asked for, kept for the session. They go to later requests to that origin
//!   from a same-origin context, and to top-level navigations. As Chrome, a response that is not
//!   from a potentially trustworthy URL, and a subframe's, do not set them. An empty header, or any
//!   empty one among several, clears the set; so does a malformed one.
//! - `Clear-Site-Data` ("cache", "cookies", "clientHints", "*") from a top-level
//!   document or a same-origin response clears the origin's set after the same response's `Accept-CH`.
//!
//! - `Critical-CH` on a navigation response (a redirect's too) whose hints its origin has just
//!   enabled and the request did not carry restarts the request once per origin
//!   ([`Store::critical_restart`]); other requests and unsafe methods never restart.
//!
//! - `<meta http-equiv="Accept-CH">` and `"Delegate-CH"` of a top-level document's parser add to the
//!   origin's set ([`Store::meta`]).
//!
//! Not done: delegation to other origins through Permissions-Policy, `Sec-CH-Width`, and the real
//! viewport/DPR values.

use http::{HeaderMap, HeaderName, HeaderValue};
use rustc_hash::FxHashMap;
use url::Url;

use crate::client::{origin_key_ref, url_origin_eq_str, OriginKey, OriginKeyLike, OriginKeyRef};

pub(crate) const ACCEPT_CH: HeaderName = HeaderName::from_static("accept-ch");
pub(crate) const CRITICAL_CH: HeaderName = HeaderName::from_static("critical-ch");

/// The hint headers a page can ask for, in the lowercase names `Accept-CH` lists them by.
const KNOWN: [&str; 25] = [
    "device-memory",
    "sec-ch-device-memory",
    "dpr",
    "sec-ch-dpr",
    "viewport-width",
    "sec-ch-viewport-width",
    "sec-ch-viewport-height",
    "width",
    "sec-ch-width",
    "rtt",
    "downlink",
    "ect",
    "sec-ch-prefers-color-scheme",
    "sec-ch-prefers-reduced-motion",
    "sec-ch-prefers-reduced-transparency",
    "sec-ch-ua",
    "sec-ch-ua-arch",
    "sec-ch-ua-platform",
    "sec-ch-ua-model",
    "sec-ch-ua-mobile",
    "sec-ch-ua-full-version",
    "sec-ch-ua-full-version-list",
    "sec-ch-ua-platform-version",
    "sec-ch-ua-bitness",
    "sec-ch-ua-wow64",
];

/// Parallel to [`KNOWN`]: precomputed Permissions Policy feature names (zero allocation).
const KNOWN_FEATURES: [&str; 25] = [
    "ch-device-memory",
    "ch-device-memory",
    "ch-dpr",
    "ch-dpr",
    "ch-viewport-width",
    "ch-viewport-width",
    "ch-viewport-height",
    "ch-width",
    "ch-width",
    "ch-rtt",
    "ch-downlink",
    "ch-ect",
    "ch-prefers-color-scheme",
    "ch-prefers-reduced-motion",
    "ch-prefers-reduced-transparency",
    "ch-ua",
    "ch-ua-arch",
    "ch-ua-platform",
    "ch-ua-model",
    "ch-ua-mobile",
    "ch-ua-full-version",
    "ch-ua-full-version-list",
    "ch-ua-platform-version",
    "ch-ua-bitness",
    "ch-ua-wow64",
];

/// Parallel to [`KNOWN`]: pre-validated static `HeaderName`s.
const KNOWN_HEADERS: [HeaderName; 25] = [
    HeaderName::from_static("device-memory"),
    HeaderName::from_static("sec-ch-device-memory"),
    HeaderName::from_static("dpr"),
    HeaderName::from_static("sec-ch-dpr"),
    HeaderName::from_static("viewport-width"),
    HeaderName::from_static("sec-ch-viewport-width"),
    HeaderName::from_static("sec-ch-viewport-height"),
    HeaderName::from_static("width"),
    HeaderName::from_static("sec-ch-width"),
    HeaderName::from_static("rtt"),
    HeaderName::from_static("downlink"),
    HeaderName::from_static("ect"),
    HeaderName::from_static("sec-ch-prefers-color-scheme"),
    HeaderName::from_static("sec-ch-prefers-reduced-motion"),
    HeaderName::from_static("sec-ch-prefers-reduced-transparency"),
    HeaderName::from_static("sec-ch-ua"),
    HeaderName::from_static("sec-ch-ua-arch"),
    HeaderName::from_static("sec-ch-ua-platform"),
    HeaderName::from_static("sec-ch-ua-model"),
    HeaderName::from_static("sec-ch-ua-mobile"),
    HeaderName::from_static("sec-ch-ua-full-version"),
    HeaderName::from_static("sec-ch-ua-full-version-list"),
    HeaderName::from_static("sec-ch-ua-platform-version"),
    HeaderName::from_static("sec-ch-ua-bitness"),
    HeaderName::from_static("sec-ch-ua-wow64"),
];

#[inline]
fn known_index(name: &str) -> Option<usize> {
    KNOWN.iter().position(|k| k.eq_ignore_ascii_case(name))
}

#[inline]
fn policy_feature_static(name: &str) -> Option<&'static str> {
    KNOWN.iter().position(|&k| k == name).map(|i| KNOWN_FEATURES[i])
}

/// Compact `Copy` bitmask over [`KNOWN`] (25 hints fit in `u32`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HintSet(u32);

impl HintSet {
    pub(crate) const EMPTY: Self = Self(0);

    #[inline]
    fn from_names(names: &[&'static str]) -> Self {
        let mut bits = 0u32;
        for &name in names {
            if let Some(i) = KNOWN.iter().position(|&k| k == name) {
                bits |= 1u32 << i;
            }
        }
        Self(bits)
    }

    #[inline]
    pub(crate) fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    fn contains_idx(self, idx: usize) -> bool {
        (self.0 & (1u32 << idx)) != 0
    }

    #[cfg(test)]
    pub(crate) fn contains(self, name: &str) -> bool {
        known_index(name).is_some_and(|i| self.contains_idx(i))
    }

    #[inline]
    fn for_each(self, mut f: impl FnMut(usize)) {
        let mut bits = self.0;
        while bits != 0 {
            let idx = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            f(idx);
        }
    }
}

/// Brand lists of the default (not overridden) agent: Chromium's GREASE brand and Chromium.
const BRANDS: &str = "\"Not.A/Brand\";v=\"99\", \"Chromium\";v=\"141\"";
const FULL_BRANDS: &str = "\"Not.A/Brand\";v=\"99.0.0.0\", \"Chromium\";v=\"141.0.0.0\"";

fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "\"macOS\""
    } else if cfg!(target_os = "windows") {
        "\"Windows\""
    } else {
        "\"Linux\""
    }
}

/// The Permissions Policy feature that controls a hint: `ch-` and the name without `sec-`
/// (`sec-ch-ua-arch` is `ch-ua-arch`, `dpr` is `ch-dpr`).
pub fn policy_feature(name: &str) -> String {
    let name = name.strip_prefix("sec-").unwrap_or(name);
    if name.starts_with("ch-") { name.to_owned() } else { format!("ch-{name}") }
}

/// The three hints sent without an `Accept-CH` opt-in.
pub(crate) fn low_entropy() -> [(HeaderName, HeaderValue); 3] {
    [
        (HeaderName::from_static("sec-ch-ua"), HeaderValue::from_static(BRANDS)),
        (HeaderName::from_static("sec-ch-ua-mobile"), HeaderValue::from_static("?0")),
        (HeaderName::from_static("sec-ch-ua-platform"), HeaderValue::from_static(platform())),
    ]
}

/// The value of one hint of [`KNOWN`]; `ua` is false when the agent is overridden (its own
/// identity is not the one these values describe: the UA hints are left out).
fn value(name: &str, ua: bool, viewport: Option<(u32, u32)>, width_hint: Option<u32>) -> Option<HeaderValue> {
    match name {
        "viewport-width" | "sec-ch-viewport-width" => {
            let w = viewport.map_or(800, |(w, _)| w);
            return HeaderValue::from_str(&w.to_string()).ok();
        }
        "sec-ch-viewport-height" => {
            let h = viewport.map_or(600, |(_, h)| h);
            return HeaderValue::from_str(&h.to_string()).ok();
        }
        "width" | "sec-ch-width" => {
            return width_hint.and_then(|w| HeaderValue::from_str(&w.to_string()).ok());
        }
        _ => {}
    }
    let v = match name {
        "device-memory" | "sec-ch-device-memory" => "8",
        "dpr" | "sec-ch-dpr" => "1",
        "rtt" => "50",
        "downlink" => "10",
        "ect" => "4g",
        "sec-ch-prefers-color-scheme" => "\"light\"",
        "sec-ch-prefers-reduced-motion" | "sec-ch-prefers-reduced-transparency" => "\"no-preference\"",
        _ if !ua => return None,
        "sec-ch-ua" => BRANDS,
        "sec-ch-ua-full-version-list" => FULL_BRANDS,
        "sec-ch-ua-platform" => platform(),
        "sec-ch-ua-mobile" => "?0",
        "sec-ch-ua-arch" => {
            if cfg!(target_arch = "aarch64") {
                "\"arm\""
            } else {
                "\"x86\""
            }
        }
        "sec-ch-ua-model" => "\"\"",
        "sec-ch-ua-full-version" => "\"141.0.0.0\"",
        "sec-ch-ua-platform-version" => "\"15.0.0\"",
        "sec-ch-ua-bitness" => "\"64\"",
        "sec-ch-ua-wow64" => "?0",
        _ => return None,
    };
    Some(HeaderValue::from_static(v))
}

/// The hints an `Accept-CH` header set lists, `None` when the response has no such header.
/// An empty value, or a malformed one (a structured-header list of tokens: whitespace inside an
/// item, an empty item) gives the empty list, which clears the origin's set as every other
/// empty header does. Unknown tokens are valid and ignored.
pub(crate) fn parse_accept_ch(headers: &HeaderMap) -> Option<Vec<&'static str>> {
    parse_hint_list(headers, &ACCEPT_CH)
}

/// The hints a `Critical-CH` header set lists (same syntax as `Accept-CH`; an empty or malformed
/// header names none).
pub(crate) fn parse_critical_ch(headers: &HeaderMap) -> Vec<&'static str> {
    parse_hint_list(headers, &CRITICAL_CH).unwrap_or_default()
}

fn parse_hint_list(headers: &HeaderMap, name: &HeaderName) -> Option<Vec<&'static str>> {
    if !headers.contains_key(name) {
        return None;
    }
    let mut hints = Vec::new();
    for v in headers.get_all(name) {
        let Ok(text) = v.to_str() else { return Some(Vec::new()) };
        let text = text.trim();
        if text.is_empty() {
            // Chrome: one empty header among several drops them all.
            return Some(Vec::new());
        }
        for item in text.split(',') {
            let token = item.split(';').next().unwrap_or("").trim();
            let valid = !token.is_empty()
                && token.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~:/".contains(c))
                && token.starts_with(|c: char| c.is_ascii_alphabetic() || c == '*');
            if !valid {
                return Some(Vec::new());
            }
            if let Some(known) = KNOWN.iter().find(|k| k.eq_ignore_ascii_case(token)) {
                if !hints.contains(known) {
                    hints.push(*known);
                }
            }
        }
    }
    Some(hints)
}

/// Whether a `Clear-Site-Data` header names a type that drops the hints: "clientHints" and the
/// types that stand for the origin's whole state ("cache", "cookies", "*"). "storage" does not
/// (it is DOM storage; Chrome keeps the persisted hints: WPT client-hints/clear-site-data/
/// clear-site-data-storage and set-*-after-clear-storage). Types are quoted strings, as the spec
/// (and Chrome's header parser) have them; an unquoted token names nothing.
pub(crate) fn clears_hints(headers: &HeaderMap) -> bool {
    headers
        .get_all(crate::dictionary::CLEAR_SITE_DATA)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| matches!(t.trim(), "\"cache\"" | "\"cookies\"" | "\"clientHints\"" | "\"*\""))
}

/// The hints a `<meta http-equiv="Accept-CH">` `content` lists (the same grammar as the header's;
/// a malformed value gives none: the element is ignored, as Chrome does).
pub(crate) fn parse_meta_accept_ch(content: &str) -> Vec<&'static str> {
    let mut h = HeaderMap::new();
    match HeaderValue::from_str(content) {
        Ok(v) => h.append(ACCEPT_CH, v),
        Err(_) => return Vec::new(),
    };
    parse_accept_ch(&h).unwrap_or_default()
}

/// The `(hint, origins)` a `<meta http-equiv="Delegate-CH">` `content` lists: `;`-separated
/// entries, each a hint name followed by the origins (URLs) it is delegated to, if any
/// (`sec-ch-dpr; dpr https://a.test https://b.test`). A malformed entry is skipped.
pub(crate) fn parse_delegate_ch(content: &str) -> Vec<(&'static str, Vec<String>)> {
    let mut out = Vec::new();
    for entry in content.split(';') {
        let mut words = entry.split_whitespace();
        let Some(name) = words.next() else { continue };
        let Some(known) = KNOWN.iter().find(|k| k.eq_ignore_ascii_case(name)) else { continue };
        let origins = words
            .filter_map(|w| Url::parse(w.trim_end_matches('/')).ok())
            .map(|u| u.origin())
            .filter(|o| o.is_tuple())
            .map(|o| o.ascii_serialization())
            .collect();
        out.push((*known, origins));
    }
    out
}

/// The hints each origin asked for through `Accept-CH`, stored as a compact `u32` bitmask.
#[derive(Default)]
pub(crate) struct Store {
    by_origin: FxHashMap<OriginKey, HintSet>,
}

impl Store {
    pub(crate) fn is_empty(&self) -> bool {
        self.by_origin.is_empty()
    }

    /// A response from `url`; `top_level` for a top-level document's, `same_origin` for one a
    /// same-origin context fetched.
    pub(crate) fn response(&mut self, url: &Url, headers: &HeaderMap, top_level: bool, same_origin: bool) {
        if !crate::cookies::is_trustworthy(url) {
            return;
        }
        let has_accept = top_level && headers.contains_key(ACCEPT_CH);
        let has_clear = (top_level || same_origin) && headers.contains_key(crate::dictionary::CLEAR_SITE_DATA);
        if !has_accept && (!has_clear || self.by_origin.is_empty()) {
            return;
        }
        let key_ref = origin_key_ref(url);
        if has_accept {
            if let Some(hints) = parse_accept_ch(headers) {
                let set = HintSet::from_names(&hints);
                if set.is_empty() {
                    self.by_origin.remove(&key_ref as &dyn OriginKeyLike);
                } else if let Some(slot) = self.by_origin.get_mut(&key_ref as &dyn OriginKeyLike) {
                    *slot = set;
                } else {
                    self.by_origin.insert(OriginKey::from_url(url), set);
                }
            }
        }
        if has_clear && clears_hints(headers) {
            self.by_origin.remove(&key_ref as &dyn OriginKeyLike);
        }
    }

    /// The hints `url`'s origin has asked for (a navigation to it carries them).
    pub(crate) fn hints_of(&self, url: &Url) -> HintSet {
        if self.by_origin.is_empty() {
            return HintSet::EMPTY;
        }
        let key_ref = origin_key_ref(url);
        self.by_origin.get(&key_ref as &dyn OriginKeyLike).copied().unwrap_or(HintSet::EMPTY)
    }

    /// Client Hints Infrastructure, "Critical-CH": whether the navigation response (`headers`, of
    /// `url`) that has just been through [`Store::response`] makes the user agent send the request
    /// again. It does when the response names hints as critical that its origin now has
    /// (`Accept-CH`, so the same response or an earlier one enabled them) and the request did not
    /// carry: `before` is the origin's set when the request was made. A hint the agent cannot send
    /// (a UA hint of an overridden agent, one its document's policy refuses) does not count, nor
    /// does one of the low-entropy UA hints, which every request of the default agent has.
    pub(crate) fn critical_restart(
        &self,
        url: &Url,
        headers: &HeaderMap,
        before: &HintSet,
        ua: bool,
        denied: &[String],
    ) -> bool {
        let key_ref = origin_key_ref(url);
        let Some(&now) = self.by_origin.get(&key_ref as &dyn OriginKeyLike) else { return false };
        let added = HintSet(now.0 & !before.0);
        if added.is_empty() {
            return false;
        }
        parse_critical_ch(headers).into_iter().any(|name| {
            let Some(idx) = known_index(name) else { return false };
            added.contains_idx(idx)
                && !(ua && matches!(name, "sec-ch-ua" | "sec-ch-ua-mobile" | "sec-ch-ua-platform"))
                && !denied.iter().any(|f| f == KNOWN_FEATURES[idx])
                && value(name, ua, None, None).is_some()
        })
    }

    /// Client Hints delegation: adds to `h` the hints the requesting top-level document's origin asked
    /// for (`delegation.top_origin`) that its `Permissions-Policy` header allows for a request to `url`'s
    /// (other) origin. A hint whose feature the header does not name, or names for other origins, is not sent.
    pub(crate) fn add_delegated(
        &self,
        url: &Url,
        delegation: &HintDelegation,
        same_origin_top: bool,
        ua: bool,
        viewport: Option<(u32, u32)>,
        width_hint: Option<u32>,
        h: &mut HeaderMap,
    ) {
        if same_origin_top && url_origin_eq_str(url, &delegation.top_origin) {
            return;
        }
        let Some(top_ref) = OriginKeyRef::from_serialized(&delegation.top_origin) else { return };
        let Some(&hints) = self.by_origin.get(&top_ref as &dyn OriginKeyLike) else { return };
        let target = url.origin().ascii_serialization();
        hints.for_each(|idx| {
            if delegation.allows(KNOWN_FEATURES[idx], &target) {
                if let Some(v) = value(KNOWN[idx], ua, viewport, width_hint) {
                    h.entry(KNOWN_HEADERS[idx].clone()).or_insert(v);
                }
            }
        });
    }

    /// Adds the hints `url`'s origin asked for to `h` (a header the request has keeps its value).
    #[cfg(test)]
    pub(crate) fn add_to(&self, url: &Url, ua: bool, h: &mut HeaderMap) {
        self.add_to_unless(url, ua, &[], None, None, h)
    }

    /// Adds the hints `url`'s origin asked for to `h` (a header the request has keeps its value),
    /// without the hints whose Permissions Policy feature (`ch-device-memory` for
    /// `sec-ch-device-memory` and `device-memory`) is in `denied`.
    pub(crate) fn add_to_unless(
        &self,
        url: &Url,
        ua: bool,
        denied: &[String],
        viewport: Option<(u32, u32)>,
        width_hint: Option<u32>,
        h: &mut HeaderMap,
    ) {
        let key_ref = origin_key_ref(url);
        let Some(&hints) = self.by_origin.get(&key_ref as &dyn OriginKeyLike) else { return };
        hints.for_each(|idx| {
            if !denied.is_empty() && denied.iter().any(|f| f == KNOWN_FEATURES[idx]) {
                return;
            }
            if let Some(v) = value(KNOWN[idx], ua, viewport, width_hint) {
                h.entry(KNOWN_HEADERS[idx].clone()).or_insert(v);
            }
        });
    }
}

/// The Client Hints a top-level document's `Permissions-Policy` header delegates to other origins
/// (`ch-device-memory=*`, `ch-dpr=("https://b.test")`): the origin whose `Accept-CH` set the document's
/// requests draw on, and per `ch-*` feature the origins (or all) allowed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HintDelegation {
    /// The document's serialized origin.
    pub top_origin: String,
    /// `(feature, everyone, origins)`.
    pub features: Vec<(String, bool, Vec<String>)>,
}

impl HintDelegation {
    fn allows(&self, feature: &str, target: &str) -> bool {
        self.features.iter().any(|(f, star, origins)| f == feature && (*star || origins.iter().any(|o| o == target)))
    }
}

/// What a document's `<meta http-equiv="Accept-CH">` and `"Delegate-CH"` elements (its parser's, not a
/// script's) enable for its own requests. Unlike the response header's they are not remembered for
/// later navigations (Chrome: WPT accept-ch-stickiness/http-equiv-same-origin-navigation).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientHintsMeta {
    /// The `Accept-CH` elements' hints: sent to the document's same-origin subresources.
    pub(crate) accept: Vec<&'static str>,
    /// The `Delegate-CH` elements' hints with the origins each is delegated to (none: the document's
    /// own origin only): sent to subresources and frames of those origins.
    pub(crate) delegate: Vec<(&'static str, Vec<String>)>,
}

impl ClientHintsMeta {
    /// From the elements' `(delegate, content)` in document order; the hints merge.
    pub fn from_metas<'a>(metas: impl IntoIterator<Item = (bool, &'a str)>) -> Self {
        let mut out = ClientHintsMeta::default();
        for (delegate, content) in metas {
            if delegate {
                out.delegate.extend(parse_delegate_ch(content));
            } else {
                for hint in parse_meta_accept_ch(content) {
                    if !out.accept.contains(&hint) {
                        out.accept.push(hint);
                    }
                }
            }
        }
        out
    }

    /// Adds the hints these elements enable for a request to `url` to `h` (a header the request has
    /// keeps its value). `doc_origin`: the requesting document's origin (`None`: opaque);
    /// `same_origin`: the request is same-origin to it; `frame`: it navigates a nested frame (the
    /// `Accept-CH` element does not reach frames: Chrome ignores it there). Hints whose Permissions
    /// Policy feature is in `denied` are left off.
    pub(crate) fn add_to(
        &self,
        url: &Url,
        doc_origin: Option<&str>,
        same_origin: bool,
        frame: bool,
        ua: bool,
        denied: &[String],
        viewport: Option<(u32, u32)>,
        width_hint: Option<u32>,
        h: &mut HeaderMap,
    ) {
        let target = url.origin().ascii_serialization();
        let own = doc_origin == Some(target.as_str());
        let mut put = |name: &'static str| {
            if !denied.is_empty() {
                if let Some(feat) = policy_feature_static(name) {
                    if denied.iter().any(|f| f == feat) {
                        return;
                    }
                } else if denied.iter().any(|f| *f == policy_feature(name)) {
                    return;
                }
            }
            if let Some(v) = value(name, ua, viewport, width_hint) {
                h.entry(HeaderName::from_static(name)).or_insert(v);
            }
        };
        if same_origin && !frame {
            for &name in &self.accept {
                put(name);
            }
        }
        for (name, origins) in &self.delegate {
            if own || origins.contains(&target) {
                put(*name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(ACCEPT_CH, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn accept_ch_parses_split_empty_and_malformed_headers() {
        assert_eq!(parse_accept_ch(&HeaderMap::new()), None);
        assert_eq!(parse_accept_ch(&headers(&["Sec-CH-DPR, DPR"])), Some(vec!["sec-ch-dpr", "dpr"]));
        assert_eq!(parse_accept_ch(&headers(&["rtt", "ect"])), Some(vec!["rtt", "ect"]));
        assert_eq!(parse_accept_ch(&headers(&["", "rtt", ""])), Some(vec![]));
        assert_eq!(parse_accept_ch(&headers(&["device memory"])), Some(vec![]));
        assert_eq!(parse_accept_ch(&headers(&["unknown-hint, rtt"])), Some(vec!["rtt"]));
    }

    fn response_headers(accept: &str, critical: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.append(ACCEPT_CH, HeaderValue::from_str(accept).unwrap());
        h.append(CRITICAL_CH, HeaderValue::from_str(critical).unwrap());
        h
    }

    #[test]
    fn critical_ch_restarts_for_newly_enabled_critical_hints_only() {
        let url = Url::parse("https://a.test/x").unwrap();
        let mut store = Store::default();
        let before = store.hints_of(&url);
        let h = response_headers("sec-ch-device-memory, device-memory", "sec-ch-device-memory, device-memory");
        store.response(&url, &h, true, true);
        assert!(store.critical_restart(&url, &h, &before, true, &[]));
        // The request that restarted carried them: no second restart.
        let again = store.hints_of(&url);
        store.response(&url, &h, true, true);
        assert!(!store.critical_restart(&url, &h, &again, true, &[]));
        // Critical hints the response did not enable (a mismatch) do not restart.
        let mut other = Store::default();
        let m = response_headers("sec-ch-device-memory", "sec-ch-viewport-width");
        other.response(&url, &m, true, true);
        assert!(!other.critical_restart(&url, &m, &HintSet::EMPTY, true, &[]));
        // Neither does a hint the document's policy refuses, nor an overridden agent's UA hint.
        let mut policy = Store::default();
        let p = response_headers("sec-ch-device-memory", "sec-ch-device-memory");
        policy.response(&url, &p, true, true);
        assert!(!policy.critical_restart(&url, &p, &HintSet::EMPTY, true, &["ch-device-memory".to_owned()]));
        let mut ua = Store::default();
        let u = response_headers("sec-ch-ua-arch", "sec-ch-ua-arch");
        ua.response(&url, &u, true, true);
        assert!(!ua.critical_restart(&url, &u, &HintSet::EMPTY, false, &[]));
        // A response that clears what it sets leaves nothing to restart for.
        let mut cleared = Store::default();
        let mut c = response_headers("sec-ch-device-memory", "sec-ch-device-memory");
        c.insert(crate::dictionary::CLEAR_SITE_DATA, HeaderValue::from_static("\"cache\""));
        cleared.response(&url, &c, true, true);
        assert!(!cleared.critical_restart(&url, &c, &HintSet::EMPTY, true, &[]));
    }

    #[test]
    fn meta_hints_are_the_documents_and_delegated_by_origin() {
        let meta = ClientHintsMeta::from_metas([
            (false, "sec-ch-dpr, rtt"),
            (false, "device memory"),
            (true, "sec-ch-viewport-width https://b.test/; downlink"),
        ]);
        assert_eq!(meta.accept, vec!["sec-ch-dpr", "rtt"]);
        assert_eq!(
            meta.delegate,
            vec![("sec-ch-viewport-width", vec!["https://b.test".to_owned()]), ("downlink", Vec::new())]
        );
        // Same-origin subresource: the Accept-CH ones and the delegated-to-self ones.
        let mut h = HeaderMap::new();
        let a = Url::parse("https://a.test/x.js").unwrap();
        meta.add_to(&a, Some("https://a.test"), true, false, true, &[], None, None, &mut h);
        assert_eq!(h.get("sec-ch-dpr").unwrap().to_str().unwrap(), "1");
        assert!(h.contains_key("rtt") && h.contains_key("downlink") && h.contains_key("sec-ch-viewport-width"));
        // A same-origin frame navigation gets only what is delegated (the Accept-CH meta skips frames).
        let mut h = HeaderMap::new();
        meta.add_to(&a, Some("https://a.test"), true, true, true, &[], None, None, &mut h);
        assert!(!h.contains_key("sec-ch-dpr") && h.contains_key("downlink"));
        // Another origin: only the hints delegated to it; a refused feature drops one.
        let b = Url::parse("https://b.test/y").unwrap();
        let mut h = HeaderMap::new();
        meta.add_to(&b, Some("https://a.test"), false, false, true, &["ch-viewport-width".to_owned()], None, None, &mut h);
        assert!(h.is_empty());
        meta.add_to(&b, Some("https://a.test"), false, false, true, &[], None, None, &mut h);
        assert!(h.contains_key("sec-ch-viewport-width") && !h.contains_key("downlink") && !h.contains_key("sec-ch-dpr"));
    }

    #[test]
    fn permissions_policy_delegates_the_top_origins_hints() {
        let top = Url::parse("https://a.test/x").unwrap();
        let mut store = Store::default();
        store.response(&top, &headers(&["sec-ch-device-memory, sec-ch-dpr"]), true, true);
        let delegation = HintDelegation {
            top_origin: "https://a.test".to_owned(),
            features: vec![
                ("ch-device-memory".to_owned(), true, Vec::new()),
                ("ch-dpr".to_owned(), false, vec!["https://c.test".to_owned()]),
            ],
        };
        let b = Url::parse("https://b.test/y").unwrap();
        let mut h = HeaderMap::new();
        store.add_delegated(&b, &delegation, false, true, None, None, &mut h);
        assert!(h.contains_key("sec-ch-device-memory") && !h.contains_key("sec-ch-dpr"));
        let mut h = HeaderMap::new();
        store.add_delegated(&Url::parse("https://c.test/").unwrap(), &delegation, false, true, None, None, &mut h);
        assert!(h.contains_key("sec-ch-dpr"));
        // Same-origin requests to the top origin use the Accept-CH path, not delegation's;
        // cross-origin requests to the top origin (`same_origin_top = false`) receive delegated hints.
        let mut h = HeaderMap::new();
        store.add_delegated(&top, &delegation, true, true, None, None, &mut h);
        assert!(h.is_empty());
        store.add_delegated(&top, &delegation, false, true, None, None, &mut h);
        assert!(h.contains_key("sec-ch-device-memory") && !h.contains_key("sec-ch-dpr"));
    }

    #[test]
    fn clear_site_data_types_must_be_quoted_strings() {
        let mut h = HeaderMap::new();
        h.insert(crate::dictionary::CLEAR_SITE_DATA, HeaderValue::from_static("cache, clientHints"));
        assert!(!clears_hints(&h));
        h.insert(crate::dictionary::CLEAR_SITE_DATA, HeaderValue::from_static("\"storage\", \"clientHints\""));
        assert!(clears_hints(&h));
    }

    #[test]
    fn clear_site_data_storage_keeps_the_hints() {
        let url = Url::parse("https://a.test/x").unwrap();
        let mut store = Store::default();
        let mut h = headers(&["sec-ch-device-memory"]);
        h.insert(crate::dictionary::CLEAR_SITE_DATA, HeaderValue::from_static("\"storage\""));
        store.response(&url, &h, true, true);
        assert!(store.hints_of(&url).contains("sec-ch-device-memory"));
    }

    #[test]
    fn hints_are_kept_per_origin_until_cleared() {
        let url = Url::parse("https://a.test/x").unwrap();
        let mut store = Store::default();
        store.response(&url, &headers(&["sec-ch-device-memory"]), true, true);
        let mut h = HeaderMap::new();
        store.add_to(&url, true, &mut h);
        assert_eq!(h.get("sec-ch-device-memory").unwrap().to_str().unwrap(), "8");
        // A subframe does not set them.
        let other = Url::parse("https://b.test/").unwrap();
        store.response(&other, &headers(&["rtt"]), false, false);
        let mut h = HeaderMap::new();
        store.add_to(&other, true, &mut h);
        assert!(h.is_empty());
        // Clear-Site-Data after the same response's Accept-CH wins.
        let mut cleared = headers(&["rtt"]);
        cleared.insert(crate::dictionary::CLEAR_SITE_DATA, HeaderValue::from_static("\"cache\""));
        store.response(&url, &cleared, true, true);
        let mut h = HeaderMap::new();
        store.add_to(&url, true, &mut h);
        assert!(h.is_empty());
    }
}
