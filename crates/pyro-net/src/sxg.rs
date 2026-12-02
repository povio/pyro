//! Signed HTTP Exchanges (`application/signed-exchange;v=b3`,
//! draft-yasskin-httpbis-origin-signed-exchanges-impl-03): binary envelope
//! parsing, CBOR response header validation, Variants-04 / Variant-Key-04
//! matching, `application/cert-chain+cbor` parsing and leaf-cert SHA-256
//! verification, and `mi-sha256-03` Merkle Integrity payload decoding.

use base64::Engine as _;
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, StatusCode};
use sha2::{Digest, Sha256};
use url::Url;

/// Magic header for SXG b3 (`sxg1-b3\0`).
pub(crate) const MAGIC_B3: &[u8; 8] = b"sxg1-b3\0";
/// Magic header for SXG b2 (`sxg1-b2\0`), used only to extract its fallback URL.
const MAGIC_B2: &[u8; 8] = b"sxg1-b2\0";
/// Maximum signature header length (16 KiB, per draft-03 §5.3).
const MAX_SIGNATURE_LEN: usize = 16 * 1024;
/// Maximum CBOR-encoded response headers length (512 KiB, per draft-03 §5.3).
const MAX_HEADER_LEN: usize = 512 * 1024;
/// Maximum validity period between `date` and `expires` (7 days).
const MAX_VALIDITY_DURATION_SECS: u64 = 7 * 24 * 60 * 60;
/// Maximum MI-SHA256-03 record size (16 KiB).
const MAX_MI_RECORD_SIZE: u64 = 16 * 1024;
/// Magic string at index 0 of `application/cert-chain+cbor`.
const CERT_CHAIN_MAGIC: &str = "\u{1F4DC}\u{26D3}";

/// Content-Type classification for Signed HTTP Exchanges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SxgContentType {
    /// `application/signed-exchange;v=b3`
    B3,
    /// `application/signed-exchange` with any other (or missing) `v` parameter.
    Unsupported,
}

/// Checks whether `headers` carries an `application/signed-exchange` Content-Type.
pub(crate) fn classify_content_type(headers: &HeaderMap) -> Option<SxgContentType> {
    let raw = headers.get(http::header::CONTENT_TYPE)?.to_str().ok()?;
    let mut parts = raw.split(';');
    let essence = parts.next()?.trim();
    if !essence.eq_ignore_ascii_case("application/signed-exchange") {
        return None;
    }
    let mut version: Option<&str> = None;
    for param in parts {
        let param = param.trim();
        if let Some((k, v)) = param.split_once('=') {
            if k.trim().eq_ignore_ascii_case("v") {
                let v = v.trim().trim_matches('"');
                version = Some(v);
            }
        }
    }
    match version {
        Some("b3") => Some(SxgContentType::B3),
        _ => Some(SxgContentType::Unsupported),
    }
}

/// Checks whether a `Content-Type` header value has essence `application/cert-chain+cbor`.
pub(crate) fn is_cert_chain_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|e| e.trim().eq_ignore_ascii_case("application/cert-chain+cbor"))
}

/// Checks whether `X-Content-Type-Options: nosniff` is present.
pub(crate) fn has_nosniff(headers: &HeaderMap) -> bool {
    headers
        .get_all(http::header::X_CONTENT_TYPE_OPTIONS)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.split(',').any(|p| p.trim().eq_ignore_ascii_case("nosniff")))
}

/// Failure category for SXG processing (maps to NEL `sxg.*` report types).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SxgErrorKind {
    ParseError,
    InvalidIntegrityHeader,
    CertFetchError,
    CertParseError,
    SignatureVerificationError,
    MiError,
    Failed,
}

impl SxgErrorKind {
    pub(crate) fn nel_type(self) -> &'static str {
        match self {
            SxgErrorKind::ParseError => "sxg.parse_error",
            SxgErrorKind::InvalidIntegrityHeader => "sxg.invalid_integrity_header",
            SxgErrorKind::CertFetchError => "sxg.cert_fetch_error",
            SxgErrorKind::CertParseError => "sxg.cert_parse_error",
            SxgErrorKind::SignatureVerificationError => "sxg.signature_verification_error",
            SxgErrorKind::MiError => "sxg.mi_error",
            SxgErrorKind::Failed => "sxg.failed",
        }
    }
}

/// Extracts only the fallback URL from a `sxg1-b3\0` or `sxg1-b2\0` envelope.
/// Used for fallback redirects on unsupported versions (`v=b2`) or non-secure origins.
pub(crate) fn extract_fallback_url(bytes: &[u8]) -> Option<Url> {
    if bytes.len() < 10 {
        return None;
    }
    let magic = &bytes[..8];
    if magic != MAGIC_B3 && magic != MAGIC_B2 {
        return None;
    }
    let fb_len = u16::from_be_bytes([bytes[8], bytes[9]]) as usize;
    if bytes.len() < 10 + fb_len {
        return None;
    }
    parse_fallback_url_bytes(&bytes[10..10 + fb_len])
}

/// Validates and parses the raw fallback URL bytes:
/// must be valid UTF-8, no leading UTF-8 BOM, valid `https:` URL, no fragment, no credentials.
fn parse_fallback_url_bytes(raw: &[u8]) -> Option<Url> {
    if raw.starts_with(b"\xEF\xBB\xBF") {
        return None;
    }
    let s = std::str::from_utf8(raw).ok()?;
    let url = Url::parse(s).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    Some(url)
}

/// Parsed SXG `b3` binary envelope (before signature/header/payload verification).
#[derive(Debug)]
pub(crate) struct SxgEnvelope<'a> {
    pub fallback_url: Url,
    pub signature_header: &'a str,
    pub cbor_headers: &'a [u8],
    pub payload: &'a [u8],
}

/// Parses a `sxg1-b3\0` binary envelope.
/// On error, returns `(SxgErrorKind::ParseError, Option<Url>)` where the `Url` is `Some`
/// if the fallback URL itself was successfully parsed before a later parse error.
pub(crate) fn parse_envelope(bytes: &[u8]) -> Result<SxgEnvelope<'_>, (SxgErrorKind, Option<Url>)> {
    if bytes.len() < 10 || &bytes[..8] != MAGIC_B3 {
        return Err((SxgErrorKind::ParseError, None));
    }
    let fb_len = u16::from_be_bytes([bytes[8], bytes[9]]) as usize;
    let pos = 10;
    if bytes.len() < pos + fb_len {
        return Err((SxgErrorKind::ParseError, None));
    }
    let Some(fallback_url) = parse_fallback_url_bytes(&bytes[pos..pos + fb_len]) else {
        return Err((SxgErrorKind::ParseError, None));
    };
    let pos = pos + fb_len;
    if bytes.len() < pos + 6 {
        return Err((SxgErrorKind::ParseError, Some(fallback_url)));
    }
    let sig_len = ((bytes[pos] as usize) << 16) | ((bytes[pos + 1] as usize) << 8) | (bytes[pos + 2] as usize);
    let hdr_len = ((bytes[pos + 3] as usize) << 16) | ((bytes[pos + 4] as usize) << 8) | (bytes[pos + 5] as usize);
    if sig_len == 0 || sig_len > MAX_SIGNATURE_LEN || hdr_len == 0 || hdr_len > MAX_HEADER_LEN {
        return Err((SxgErrorKind::ParseError, Some(fallback_url)));
    }
    let pos = pos + 6;
    if bytes.len() < pos + sig_len + hdr_len {
        return Err((SxgErrorKind::ParseError, Some(fallback_url)));
    }
    let sig_bytes = &bytes[pos..pos + sig_len];
    let Ok(signature_header) = std::str::from_utf8(sig_bytes) else {
        return Err((SxgErrorKind::ParseError, Some(fallback_url)));
    };
    let cbor_headers = &bytes[pos + sig_len..pos + sig_len + hdr_len];
    let payload = &bytes[pos + sig_len + hdr_len..];
    Ok(SxgEnvelope { fallback_url, signature_header, cbor_headers, payload })
}

/// Parsed SXG `Signature` header parameters (first signature in the list).
#[derive(Debug, Clone)]
pub(crate) struct SxgSignature {
    pub cert_url: Url,
    pub cert_sha256: [u8; 32],
}

/// Parses and validates the SXG `Signature` header value against `fallback_url`.
pub(crate) fn parse_and_validate_signature(
    raw: &str,
    fallback_url: &Url,
) -> Result<SxgSignature, SxgErrorKind> {
    // Only take the first parameterized identifier (comma separates multiple signatures,
    // respecting quoted strings).
    let first = split_first_signature(raw);
    let mut parts = split_params(first);
    let _label = parts.next().ok_or(SxgErrorKind::ParseError)?;

    let mut sig: Option<Vec<u8>> = None;
    let mut integrity: Option<String> = None;
    let mut cert_url_str: Option<String> = None;
    let mut cert_sha256: Option<Vec<u8>> = None;
    let mut validity_url_str: Option<String> = None;
    let mut date: Option<u64> = None;
    let mut expires: Option<u64> = None;

    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            continue;
        }
        let (name, val) = param.split_once('=').ok_or(SxgErrorKind::ParseError)?;
        let name = name.trim();
        let val = val.trim();
        match name {
            "sig" => {
                if sig.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                sig = Some(parse_byte_sequence(val).ok_or(SxgErrorKind::ParseError)?);
            }
            "integrity" => {
                if integrity.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                integrity = Some(parse_quoted_string(val).ok_or(SxgErrorKind::ParseError)?);
            }
            "cert-url" => {
                if cert_url_str.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                cert_url_str = Some(parse_quoted_string(val).ok_or(SxgErrorKind::ParseError)?);
            }
            "cert-sha256" => {
                if cert_sha256.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                cert_sha256 = Some(parse_byte_sequence(val).ok_or(SxgErrorKind::ParseError)?);
            }
            "validity-url" => {
                if validity_url_str.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                validity_url_str = Some(parse_quoted_string(val).ok_or(SxgErrorKind::ParseError)?);
            }
            "date" => {
                if date.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                date = Some(val.parse::<u64>().map_err(|_| SxgErrorKind::ParseError)?);
            }
            "expires" => {
                if expires.is_some() {
                    return Err(SxgErrorKind::ParseError);
                }
                expires = Some(val.parse::<u64>().map_err(|_| SxgErrorKind::ParseError)?);
            }
            _ => {}
        }
    }

    let _sig = sig.ok_or(SxgErrorKind::ParseError)?;
    let integrity = integrity.ok_or(SxgErrorKind::ParseError)?;
    let cert_url_str = cert_url_str.ok_or(SxgErrorKind::ParseError)?;
    let cert_sha256_vec = cert_sha256.ok_or(SxgErrorKind::ParseError)?;
    let validity_url_str = validity_url_str.ok_or(SxgErrorKind::ParseError)?;
    let date = date.ok_or(SxgErrorKind::ParseError)?;
    let expires = expires.ok_or(SxgErrorKind::ParseError)?;

    if integrity != "digest/mi-sha256-03" {
        return Err(SxgErrorKind::InvalidIntegrityHeader);
    }

    let cert_sha256: [u8; 32] = cert_sha256_vec
        .try_into()
        .map_err(|_| SxgErrorKind::ParseError)?;

    let cert_url = Url::parse(&cert_url_str).map_err(|_| SxgErrorKind::ParseError)?;
    if !matches!(cert_url.scheme(), "https" | "data") {
        return Err(SxgErrorKind::ParseError);
    }
    if cert_url.scheme() == "https" && cert_url.fragment().is_some() {
        return Err(SxgErrorKind::ParseError);
    }

    let validity_url = Url::parse(&validity_url_str).map_err(|_| SxgErrorKind::ParseError)?;
    if validity_url.scheme() != "https" || validity_url.fragment().is_some() {
        return Err(SxgErrorKind::ParseError);
    }
    if !same_origin(&validity_url, fallback_url) {
        return Err(SxgErrorKind::ParseError);
    }

    if expires <= date || expires - date > MAX_VALIDITY_DURATION_SECS {
        return Err(SxgErrorKind::SignatureVerificationError);
    }

    Ok(SxgSignature { cert_url, cert_sha256 })
}

fn split_first_signature(s: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quotes => escaped = true,
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => return &s[..i],
            _ => {}
        }
    }
    s
}

fn split_params(s: &str) -> impl Iterator<Item = &str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, b) in s.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quotes => escaped = true,
            b'"' => in_quotes = !in_quotes,
            b';' if !in_quotes => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out.into_iter()
}

fn parse_byte_sequence(s: &str) -> Option<Vec<u8>> {
    let inner = s.strip_prefix('*')?.strip_suffix('*')?;
    base64::engine::general_purpose::STANDARD.decode(inner).ok()
}

fn parse_quoted_string(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(chars.next()?);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Validated inner response headers from the SXG CBOR map.
#[derive(Debug)]
pub(crate) struct InnerResponseHeaders {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub mi_digest: [u8; 32],
}

/// Uncached / stateful / hop-by-hop response headers forbidden inside an SXG
/// (draft-yasskin-httpbis-origin-signed-exchanges-impl-03 §4.1).
const FORBIDDEN_INNER_HEADERS: &[&str] = &[
    "authentication-control",
    "authentication-info",
    "clear-site-data",
    "connection",
    "keep-alive",
    "optional-www-authenticate",
    "proxy-authenticate",
    "proxy-connection",
    "public-key-pins",
    "public-key-pins-report-only",
    "sec-websocket-accept",
    "set-cookie",
    "set-cookie2",
    "setprofile",
    "strict-transport-security",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "www-authenticate",
];

/// Parses the CBOR response headers, checks all SXG header rules (status,
/// forbidden headers, cacheability, nested SXG, Variants-04/Variant-Key-04,
/// `content-encoding: mi-sha256-03`, and `digest: mi-sha256-03=...`).
pub(crate) fn parse_and_validate_inner_headers(
    cbor_bytes: &[u8],
    request_headers: &HeaderMap,
) -> Result<InnerResponseHeaders, SxgErrorKind> {
    let (val, rest) = decode_cbor(cbor_bytes).ok_or(SxgErrorKind::ParseError)?;
    if !rest.is_empty() {
        return Err(SxgErrorKind::ParseError);
    }
    let CborValue::Map(entries) = val else {
        return Err(SxgErrorKind::ParseError);
    };

    let mut status: Option<StatusCode> = None;
    let mut headers = HeaderMap::new();
    let mut variants: Option<String> = None;
    let mut variant_key: Option<String> = None;
    let mut digest_value: Option<String> = None;
    let mut content_encoding_value: Option<String> = None;

    for (k, v) in entries {
        let (CborValue::Bstr(k_bytes), CborValue::Bstr(v_bytes)) = (k, v) else {
            return Err(SxgErrorKind::ParseError);
        };
        let key = std::str::from_utf8(k_bytes).map_err(|_| SxgErrorKind::ParseError)?;
        if key == ":status" {
            if status.is_some() || v_bytes.len() != 3 || !v_bytes.iter().all(|b| b.is_ascii_digit()) {
                return Err(SxgErrorKind::ParseError);
            }
            let code_str = std::str::from_utf8(v_bytes).map_err(|_| SxgErrorKind::ParseError)?;
            let code: u16 = code_str.parse().map_err(|_| SxgErrorKind::ParseError)?;
            status = Some(StatusCode::from_u16(code).map_err(|_| SxgErrorKind::ParseError)?);
            continue;
        }
        // Other pseudo-headers or uppercase header names are forbidden in SXG.
        if key.starts_with(':') || key.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err(SxgErrorKind::ParseError);
        }
        if FORBIDDEN_INNER_HEADERS.contains(&key) {
            return Err(SxgErrorKind::ParseError);
        }
        let name = HeaderName::from_bytes(key.as_bytes()).map_err(|_| SxgErrorKind::ParseError)?;
        if headers.contains_key(&name) {
            return Err(SxgErrorKind::ParseError);
        }
        let value = HeaderValue::from_bytes(v_bytes).map_err(|_| SxgErrorKind::ParseError)?;

        if key == "cache-control" {
            let cc = std::str::from_utf8(v_bytes).map_err(|_| SxgErrorKind::ParseError)?;
            if is_non_cacheable_control(cc) {
                return Err(SxgErrorKind::ParseError);
            }
        } else if key == "content-type" {
            // Nested SXG is forbidden (`nested-sxg.tentative.html`).
            if let Ok(ct) = std::str::from_utf8(v_bytes) {
                if ct.split(';').next().is_some_and(|e| e.trim().eq_ignore_ascii_case("application/signed-exchange")) {
                    return Err(SxgErrorKind::ParseError);
                }
            }
        } else if key == "variants-04" {
            variants = Some(std::str::from_utf8(v_bytes).map_err(|_| SxgErrorKind::ParseError)?.to_owned());
        } else if key == "variant-key-04" {
            variant_key = Some(std::str::from_utf8(v_bytes).map_err(|_| SxgErrorKind::ParseError)?.to_owned());
        } else if key == "digest" {
            digest_value = Some(std::str::from_utf8(v_bytes).map_err(|_| SxgErrorKind::ParseError)?.to_owned());
        } else if key == "content-encoding" {
            content_encoding_value = Some(std::str::from_utf8(v_bytes).map_err(|_| SxgErrorKind::ParseError)?.to_owned());
        }

        headers.insert(name, value);
    }

    let status = status.ok_or(SxgErrorKind::ParseError)?;
    // SXG inner status must be a cacheable status (200 in practice).
    if status != StatusCode::OK {
        return Err(SxgErrorKind::ParseError);
    }

    // Check Variants-04 / Variant-Key-04 matching.
    match (variants.as_deref(), variant_key.as_deref()) {
        (Some(v), Some(vk)) => {
            if !variants_04_match(v, vk, request_headers) {
                return Err(SxgErrorKind::Failed);
            }
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(SxgErrorKind::ParseError);
        }
        (None, None) => {}
    }

    // Check Content-Encoding ends with `mi-sha256-03` and strip it from delivered headers.
    let ce = content_encoding_value.ok_or(SxgErrorKind::ParseError)?;
    let mut encodings: Vec<&str> = ce.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    if encodings.last().is_none_or(|last| !last.eq_ignore_ascii_case("mi-sha256-03")) {
        return Err(SxgErrorKind::ParseError);
    }
    encodings.pop();
    if encodings.is_empty() {
        headers.remove(http::header::CONTENT_ENCODING);
    } else if let Ok(v) = HeaderValue::from_str(&encodings.join(", ")) {
        headers.insert(http::header::CONTENT_ENCODING, v);
    }

    // Parse `Digest: mi-sha256-03=<base64>`.
    let digest_str = digest_value.ok_or(SxgErrorKind::ParseError)?;
    let mi_digest = parse_mi_digest(&digest_str).ok_or(SxgErrorKind::ParseError)?;

    Ok(InnerResponseHeaders { status, headers, mi_digest })
}

fn is_non_cacheable_control(cc: &str) -> bool {
    for directive in cc.split(',') {
        let token = directive.split('=').next().unwrap_or("").trim();
        if token.eq_ignore_ascii_case("no-store")
            || token.eq_ignore_ascii_case("private")
            || token.eq_ignore_ascii_case("no-cache")
        {
            return true;
        }
    }
    false
}

/// Evaluates `Variants-04` and `Variant-Key-04` against `request_headers`
/// (draft-ietf-httpbis-variants-04).
fn variants_04_match(variants: &str, variant_key: &str, request_headers: &HeaderMap) -> bool {
    let mut axes: Vec<(&str, Vec<&str>)> = Vec::new();
    for item in variants.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let mut parts = item.split(';').map(str::trim).filter(|s| !s.is_empty());
        let Some(field_name) = parts.next() else {
            return false;
        };
        let available: Vec<&str> = parts.collect();
        if available.is_empty() {
            return false;
        }
        axes.push((field_name, available));
    }
    if axes.is_empty() {
        return false;
    }

    // For each axis, select the preferred available value given the request header.
    let mut selected: Vec<String> = Vec::with_capacity(axes.len());
    for (field_name, available) in &axes {
        let chosen = select_variant_axis(field_name, available, request_headers);
        selected.push(chosen);
    }

    // Variant-Key-04 is a comma-separated list of semicolon-separated key tuples.
    for key_group in variant_key.split(',') {
        let key_group = key_group.trim();
        if key_group.is_empty() {
            continue;
        }
        let keys: Vec<&str> = key_group.split(';').map(str::trim).collect();
        if keys.len() == selected.len()
            && keys.iter().zip(selected.iter()).all(|(k, s)| k.eq_ignore_ascii_case(s))
        {
            return true;
        }
    }
    false
}

fn select_variant_axis(field_name: &str, available: &[&str], request_headers: &HeaderMap) -> String {
    if let Some(req_val) = request_headers
        .get(field_name.to_ascii_lowercase().as_str())
        .and_then(|v| v.to_str().ok())
    {
        // Parse weighted list (e.g. "en-US,en;q=0.9") and pick the highest-q matching entry.
        let mut prefs: Vec<(&str, f32)> = req_val
            .split(',')
            .filter_map(|item| {
                let mut parts = item.split(';');
                let tag = parts.next()?.trim();
                if tag.is_empty() {
                    return None;
                }
                let mut q = 1.0f32;
                for p in parts {
                    if let Some((k, v)) = p.trim().split_once('=') {
                        if k.trim().eq_ignore_ascii_case("q") {
                            if let Ok(parsed) = v.trim().parse::<f32>() {
                                q = parsed;
                            }
                        }
                    }
                }
                Some((tag, q))
            })
            .filter(|(_, q)| *q > 0.0)
            .collect();
        prefs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        for (tag, _) in prefs {
            if let Some(m) = available.iter().find(|a| a.eq_ignore_ascii_case(tag)) {
                return (*m).to_owned();
            }
            if let Some(prefix) = tag.split('-').next() {
                if let Some(m) = available.iter().find(|a| a.eq_ignore_ascii_case(prefix)) {
                    return (*m).to_owned();
                }
            }
        }
    }
    // Default fallback in Variants-04 is the first available value.
    available[0].to_owned()
}

fn parse_mi_digest(digest: &str) -> Option<[u8; 32]> {
    for part in digest.split(',') {
        let part = part.trim();
        if let Some((alg, val)) = part.split_once('=') {
            if alg.trim().eq_ignore_ascii_case("mi-sha256-03") {
                let decoded = base64::engine::general_purpose::STANDARD.decode(val.trim()).ok()?;
                return decoded.try_into().ok();
            }
        }
    }
    None
}

/// Decodes a `data:` cert-url into raw `application/cert-chain+cbor` bytes.
pub(crate) fn decode_data_cert_url(url: &Url) -> Result<Vec<u8>, SxgErrorKind> {
    let parsed = data_url::DataUrl::process(url.as_str()).map_err(|_| SxgErrorKind::CertFetchError)?;
    let mime = parsed.mime_type();
    if !mime.type_.eq_ignore_ascii_case("application")
        || !mime.subtype.eq_ignore_ascii_case("cert-chain+cbor")
    {
        return Err(SxgErrorKind::CertFetchError);
    }
    let (body, _) = parsed.decode_to_vec().map_err(|_| SxgErrorKind::CertFetchError)?;
    Ok(body)
}

/// Parses an `application/cert-chain+cbor` payload and verifies that the leaf
/// certificate's SHA-256 matches `expected_cert_sha256`.
pub(crate) fn parse_and_verify_cert_chain(
    bytes: &[u8],
    expected_cert_sha256: &[u8; 32],
) -> Result<Vec<u8>, SxgErrorKind> {
    let (val, rest) = decode_cbor(bytes).ok_or(SxgErrorKind::CertParseError)?;
    if !rest.is_empty() {
        return Err(SxgErrorKind::CertParseError);
    }
    let CborValue::Array(items) = val else {
        return Err(SxgErrorKind::CertParseError);
    };
    if items.len() < 2 {
        return Err(SxgErrorKind::CertParseError);
    }
    match &items[0] {
        CborValue::Tstr(magic) if *magic == CERT_CHAIN_MAGIC => {}
        _ => return Err(SxgErrorKind::CertParseError),
    }
    let CborValue::Map(leaf_map) = &items[1] else {
        return Err(SxgErrorKind::CertParseError);
    };
    let mut leaf_cert: Option<&[u8]> = None;
    for (k, v) in leaf_map {
        if let (CborValue::Tstr("cert"), CborValue::Bstr(der)) = (k, v) {
            leaf_cert = Some(der);
        }
    }
    let leaf_cert = leaf_cert.ok_or(SxgErrorKind::CertParseError)?;
    if leaf_cert.is_empty() {
        return Err(SxgErrorKind::CertParseError);
    }
    let digest: [u8; 32] = Sha256::digest(leaf_cert).into();
    if &digest != expected_cert_sha256 {
        return Err(SxgErrorKind::SignatureVerificationError);
    }
    Ok(leaf_cert.to_vec())
}

/// Decodes and verifies a `mi-sha256-03` payload against `expected_digest`.
/// Returns `(decoded_body, encoded_payload_len)`.
pub(crate) fn decode_mi_sha256_03(
    payload: &[u8],
    expected_digest: &[u8; 32],
) -> Result<(Vec<u8>, u64), SxgErrorKind> {
    let encoded_len = payload.len() as u64;
    if payload.is_empty() {
        let empty_hash: [u8; 32] = Sha256::digest([]).into();
        if &empty_hash == expected_digest {
            return Ok((Vec::new(), 0));
        }
        return Err(SxgErrorKind::MiError);
    }
    if payload.len() < 8 {
        return Err(SxgErrorKind::MiError);
    }
    let record_size = u64::from_be_bytes(payload[..8].try_into().unwrap());
    if record_size == 0 || record_size > MAX_MI_RECORD_SIZE {
        return Err(SxgErrorKind::MiError);
    }
    let rs = record_size as usize;
    let rest = &payload[8..];
    if rest.is_empty() {
        return Err(SxgErrorKind::MiError);
    }

    let mut records: Vec<(&[u8], Option<&[u8]>)> = Vec::new();
    let mut pos = 0usize;
    loop {
        let rem = rest.len() - pos;
        if rem == 0 {
            // Trailing proof without a final record is invalid.
            return Err(SxgErrorKind::MiError);
        }
        if rem <= rs {
            records.push((&rest[pos..], None));
            break;
        }
        if rem < rs + 32 {
            return Err(SxgErrorKind::MiError);
        }
        let data = &rest[pos..pos + rs];
        let proof = &rest[pos + rs..pos + rs + 32];
        records.push((data, Some(proof)));
        pos += rs + 32;
    }

    // Verify Merkle proof chain from the last record back to record 0.
    let last_data = records.last().ok_or(SxgErrorKind::MiError)?.0;
    let mut hasher = Sha256::new();
    hasher.update(last_data);
    hasher.update([0x00]);
    let mut h: [u8; 32] = hasher.finalize().into();

    for (data, proof) in records[..records.len() - 1].iter().rev() {
        let proof = proof.ok_or(SxgErrorKind::MiError)?;
        if proof != h.as_slice() {
            return Err(SxgErrorKind::MiError);
        }
        let mut hasher = Sha256::new();
        hasher.update(data);
        hasher.update(proof);
        hasher.update([0x01]);
        h = hasher.finalize().into();
    }

    if &h != expected_digest {
        return Err(SxgErrorKind::MiError);
    }

    let total_decoded: usize = records.iter().map(|(d, _)| d.len()).sum();
    let mut decoded = Vec::with_capacity(total_decoded);
    for (data, _) in records {
        decoded.extend_from_slice(data);
    }
    Ok((decoded, encoded_len))
}

/// Minimal CBOR value representation for SXG response headers and cert-chain+cbor.
#[derive(Debug)]
enum CborValue<'a> {
    Uint,
    Bstr(&'a [u8]),
    Tstr(&'a str),
    Array(Vec<CborValue<'a>>),
    Map(Vec<(CborValue<'a>, CborValue<'a>)>),
}

const MAX_CBOR_DEPTH: usize = 16;

fn decode_cbor(bytes: &[u8]) -> Option<(CborValue<'_>, &[u8])> {
    decode_cbor_depth(bytes, 0)
}

fn decode_cbor_depth(bytes: &[u8], depth: usize) -> Option<(CborValue<'_>, &[u8])> {
    if depth > MAX_CBOR_DEPTH || bytes.is_empty() {
        return None;
    }
    let first = bytes[0];
    let major = first >> 5;
    let ai = first & 0x1f;
    let (arg, mut rest) = decode_cbor_arg(ai, &bytes[1..])?;
    match major {
        0 => Some((CborValue::Uint, rest)),
        2 => {
            let len = usize::try_from(arg).ok()?;
            if rest.len() < len {
                return None;
            }
            Some((CborValue::Bstr(&rest[..len]), &rest[len..]))
        }
        3 => {
            let len = usize::try_from(arg).ok()?;
            if rest.len() < len {
                return None;
            }
            let s = std::str::from_utf8(&rest[..len]).ok()?;
            Some((CborValue::Tstr(s), &rest[len..]))
        }
        4 => {
            let len = usize::try_from(arg).ok()?;
            if len > rest.len() {
                return None;
            }
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                let (item, next) = decode_cbor_depth(rest, depth + 1)?;
                items.push(item);
                rest = next;
            }
            Some((CborValue::Array(items), rest))
        }
        5 => {
            let len = usize::try_from(arg).ok()?;
            if len > rest.len() / 2 {
                return None;
            }
            let mut entries = Vec::with_capacity(len);
            for _ in 0..len {
                let (k, next) = decode_cbor_depth(rest, depth + 1)?;
                let (v, next) = decode_cbor_depth(next, depth + 1)?;
                entries.push((k, v));
                rest = next;
            }
            Some((CborValue::Map(entries), rest))
        }
        _ => None,
    }
}

fn decode_cbor_arg(ai: u8, bytes: &[u8]) -> Option<(u64, &[u8])> {
    match ai {
        0..=23 => Some((ai as u64, bytes)),
        24 => Some((*bytes.first()? as u64, &bytes[1..])),
        25 => {
            let b: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
            Some((u16::from_be_bytes(b) as u64, &bytes[2..]))
        }
        26 => {
            let b: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
            Some((u32::from_be_bytes(b) as u64, &bytes[4..]))
        }
        27 => {
            let b: [u8; 8] = bytes.get(..8)?.try_into().ok()?;
            Some((u64::from_be_bytes(b), &bytes[8..]))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_classification() {
        let mut h = HeaderMap::new();
        h.insert(http::header::CONTENT_TYPE, HeaderValue::from_static("application/signed-exchange;v=b3"));
        assert_eq!(classify_content_type(&h), Some(SxgContentType::B3));

        h.insert(http::header::CONTENT_TYPE, HeaderValue::from_static("application/signed-exchange;v=b2"));
        assert_eq!(classify_content_type(&h), Some(SxgContentType::Unsupported));

        h.insert(http::header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
        assert_eq!(classify_content_type(&h), None);
    }

    #[test]
    fn variants_04_matching() {
        let req = HeaderMap::new();
        assert!(variants_04_match("accept-language;en", "en", &req));
        assert!(!variants_04_match("accept-language;en", "unknown", &req));
    }

    #[test]
    fn mice_roundtrip() {
        let body = b"hello world, this is a merkle integrity test payload!";
        let rs = 16usize;
        let chunks: Vec<&[u8]> = body.chunks(rs).collect();
        let mut hashes: Vec<[u8; 32]> = vec![[0; 32]; chunks.len()];
        let last = chunks.len() - 1;
        let mut hasher = Sha256::new();
        hasher.update(chunks[last]);
        hasher.update([0x00]);
        hashes[last] = hasher.finalize().into();
        for i in (0..last).rev() {
            let mut hasher = Sha256::new();
            hasher.update(chunks[i]);
            hasher.update(hashes[i + 1]);
            hasher.update([0x01]);
            hashes[i] = hasher.finalize().into();
        }
        let mut payload = Vec::new();
        payload.extend_from_slice(&(rs as u64).to_be_bytes());
        for (i, chunk) in chunks.iter().enumerate() {
            payload.extend_from_slice(chunk);
            if i < last {
                payload.extend_from_slice(&hashes[i + 1]);
            }
        }
        let (decoded, enc_len) = decode_mi_sha256_03(&payload, &hashes[0]).unwrap();
        assert_eq!(decoded, body);
        assert_eq!(enc_len, payload.len() as u64);

        // Corrupting the payload must fail.
        payload.extend_from_slice(b"garbage");
        assert_eq!(decode_mi_sha256_03(&payload, &hashes[0]), Err(SxgErrorKind::MiError));
    }
}
