//! Device Bound Session Credentials (<https://w3c.github.io/webappsec-dbsc/>): the session store,
//! the header and instruction parsers, scope matching and the signed registration/refresh JWT.
//! The requests themselves (registration, refresh, the held request) are `client/dbsc_io.rs`.
//!
//! A session is registered by a `Secure-Session-Registration` response header, bound to a key pair
//! the embedder generates ([`KeyFactory`]: the signature code lives in pyro-webapi, which this
//! crate cannot depend on) and kept per client, so per browser context, together with the cookie
//! jar it protects. The private key never leaves the [`SessionKey`] object: the trait has no
//! export, and no script API reaches the store.
//!
//! Idle cost: the store is empty until a registration succeeds, and every hot-path hook starts
//! with an atomic load of "any session exists".

use std::sync::Arc;

use base64::Engine as _;
use http::{HeaderMap, HeaderName};
use sha2::{Digest, Sha256};
use url::Url;

use crate::cookies::{self, Cookie, CookieJar, SameSite, SiteContext};

pub const SECURE_SESSION_REGISTRATION: HeaderName = HeaderName::from_static("secure-session-registration");
pub const SECURE_SESSION_CHALLENGE: HeaderName = HeaderName::from_static("secure-session-challenge");
pub const SECURE_SESSION_RESPONSE: HeaderName = HeaderName::from_static("secure-session-response");
pub const SEC_SECURE_SESSION_ID: HeaderName = HeaderName::from_static("sec-secure-session-id");

/// A session's key pair: signs the proofs, shows its public half, and nothing else.
pub trait SessionKey: Send + Sync {
    /// The JWS algorithm name (`RS256` or `ES256`).
    fn alg(&self) -> &'static str;
    /// The public JWK members RFC 7638 names for the key type (`kty`, `n`, `e` for RSA; `crv`,
    /// `kty`, `x`, `y` for EC), values base64url without padding where binary.
    fn jwk(&self) -> Vec<(&'static str, String)>;
    /// The signature of `data` in the JWS form (RSASSA-PKCS1-v1_5 SHA-256, or ECDSA P-256 as r || s).
    fn sign(&self, data: &[u8]) -> Option<Vec<u8>>;
}

/// Makes the keys of new sessions (the embedder's crypto).
pub trait KeyFactory: Send + Sync {
    /// A fresh key pair for `alg` (`RS256`, `ES256`), `None` when it is not supported.
    fn generate(&self, alg: &str) -> Option<Arc<dyn SessionKey>>;
}

pub(crate) fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn jwk_json(key: &dyn SessionKey) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for (name, value) in key.jwk() {
        map.insert(name.to_owned(), serde_json::Value::String(value));
    }
    serde_json::Value::Object(map)
}

/// The RFC 7638 thumbprint of the key (what `provider_key` names): its members in name order, as
/// compact JSON.
pub(crate) fn thumbprint(key: &dyn SessionKey) -> String {
    let mut members = key.jwk();
    members.sort_by_key(|(name, _)| *name);
    let json: Vec<String> =
        members.iter().map(|(name, value)| format!("{}:{}", serde_json::json!(name), serde_json::json!(value))).collect();
    b64url(&Sha256::digest(format!("{{{}}}", json.join(",")).as_bytes()))
}

/// The DBSC proof: a compact JWS `typ: dbsc+jwt`, with the public key in the header at registration
/// only (§9.10). `aud` is the endpoint it is sent to.
pub(crate) fn make_jwt(
    key: &dyn SessionKey,
    with_jwk: bool,
    aud: &str,
    challenge: Option<&str>,
    authorization: Option<&str>,
    sub: Option<&str>,
    now_secs: u64,
) -> Option<String> {
    let mut header = serde_json::json!({ "alg": key.alg(), "typ": "dbsc+jwt" });
    if with_jwk {
        header["jwk"] = jwk_json(key);
    }
    let mut payload = serde_json::json!({ "aud": aud, "iat": now_secs });
    if let Some(c) = challenge {
        payload["jti"] = c.into();
    }
    if let Some(a) = authorization {
        payload["authorization"] = a.into();
    }
    if let Some(s) = sub {
        payload["sub"] = s.into();
    }
    let signing_input = format!("{}.{}", b64url(header.to_string().as_bytes()), b64url(payload.to_string().as_bytes()));
    let signature = key.sign(signing_input.as_bytes())?;
    Some(format!("{signing_input}.{}", b64url(&signature)))
}

// ----- Structured Fields (RFC 8941), the part the DBSC headers use ------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Bare {
    Token(String),
    Str(String),
    Other,
}

#[derive(Debug, Default)]
pub(crate) struct Member {
    /// `(a b c)`: the tokens of an inner list.
    pub inner: Option<Vec<Bare>>,
    /// A plain item.
    pub item: Option<Bare>,
    pub params: Vec<(String, Bare)>,
}

impl Member {
    fn param_str(&self, name: &str) -> Option<Option<&str>> {
        match self.params.iter().find(|(k, _)| k == name) {
            None => Some(None),
            Some((_, Bare::Str(s))) => Some(Some(s.as_str())),
            Some(_) => None,
        }
    }
}

fn skip(b: &[u8], i: &mut usize, set: &[u8]) {
    while *i < b.len() && set.contains(&b[*i]) {
        *i += 1;
    }
}

fn is_tchar(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~:/".contains(&c)
}

fn parse_bare(b: &[u8], i: &mut usize) -> Option<Bare> {
    match *b.get(*i)? {
        b'"' => {
            *i += 1;
            let mut s = String::new();
            loop {
                match *b.get(*i)? {
                    b'\\' => {
                        *i += 1;
                        match *b.get(*i)? {
                            c @ (b'"' | b'\\') => s.push(c as char),
                            _ => return None,
                        }
                    }
                    b'"' => break,
                    c if (0x20..0x7f).contains(&c) => s.push(c as char),
                    _ => return None,
                }
                *i += 1;
            }
            *i += 1;
            Some(Bare::Str(s))
        }
        b'?' => {
            *i += 1;
            (matches!(b.get(*i), Some(b'0' | b'1'))).then(|| {
                *i += 1;
                Bare::Other
            })
        }
        b':' => {
            *i += 1;
            while *b.get(*i)? != b':' {
                *i += 1;
            }
            *i += 1;
            Some(Bare::Other)
        }
        c if c == b'-' || c.is_ascii_digit() => {
            *i += 1;
            while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'.') {
                *i += 1;
            }
            Some(Bare::Other)
        }
        c if c.is_ascii_alphabetic() || c == b'*' => {
            let start = *i;
            while *i < b.len() && is_tchar(b[*i]) {
                *i += 1;
            }
            Some(Bare::Token(String::from_utf8_lossy(&b[start..*i]).into_owned()))
        }
        _ => None,
    }
}

fn parse_params(b: &[u8], i: &mut usize) -> Option<Vec<(String, Bare)>> {
    let mut params = Vec::new();
    while b.get(*i) == Some(&b';') {
        *i += 1;
        skip(b, i, b" ");
        let start = *i;
        if !b.get(*i).is_some_and(|c| c.is_ascii_lowercase() || *c == b'*') {
            return None;
        }
        while *i < b.len() && (b[*i].is_ascii_lowercase() || b[*i].is_ascii_digit() || b"_-.*".contains(&b[*i])) {
            *i += 1;
        }
        let key = String::from_utf8_lossy(&b[start..*i]).into_owned();
        let value = if b.get(*i) == Some(&b'=') {
            *i += 1;
            parse_bare(b, i)?
        } else {
            Bare::Other
        };
        params.push((key, value));
    }
    Some(params)
}

fn parse_member(b: &[u8], i: &mut usize) -> Option<Member> {
    let mut m = Member::default();
    if b.get(*i) == Some(&b'(') {
        *i += 1;
        let mut items = Vec::new();
        loop {
            skip(b, i, b" ");
            if *b.get(*i)? == b')' {
                *i += 1;
                break;
            }
            items.push(parse_bare(b, i)?);
            parse_params(b, i)?;
            if !matches!(b.get(*i), Some(b' ' | b')')) {
                return None;
            }
        }
        m.inner = Some(items);
    } else {
        m.item = Some(parse_bare(b, i)?);
    }
    m.params = parse_params(b, i)?;
    Some(m)
}

/// A list field; `None` when it does not parse (the whole header is then ignored).
pub(crate) fn parse_list(s: &str) -> Option<Vec<Member>> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    skip(b, &mut i, b" \t");
    while i < b.len() {
        out.push(parse_member(b, &mut i)?);
        skip(b, &mut i, b" \t");
        if i == b.len() {
            break;
        }
        if b[i] != b',' {
            return None;
        }
        i += 1;
        skip(b, &mut i, b" \t");
        if i == b.len() {
            return None;
        }
    }
    Some(out)
}

/// One `Secure-Session-Registration` list member that passed the checks of §9.1.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Registration {
    /// The supported algorithms the header offered, in its order.
    pub algs: Vec<String>,
    pub path: String,
    pub challenge: Option<String>,
    pub authorization: Option<String>,
    pub provider_session_id: Option<String>,
    pub provider_url: Option<String>,
    pub provider_key: Option<String>,
}

pub(crate) fn parse_registrations(headers: &HeaderMap) -> Vec<Registration> {
    let mut out = Vec::new();
    for value in headers.get_all(SECURE_SESSION_REGISTRATION) {
        let Some(list) = value.to_str().ok().and_then(parse_list) else { continue };
        for m in list {
            if out.len() >= MAX_REGISTRATIONS_PER_RESPONSE {
                return out;
            }
            let Some(inner) = &m.inner else { continue };
            let Some(Some(path)) = m.param_str("path") else { continue };
            let (Some(challenge), Some(authorization)) = (m.param_str("challenge"), m.param_str("authorization")) else {
                continue;
            };
            let (Some(psid), Some(purl), Some(pkey)) =
                (m.param_str("provider_session_id"), m.param_str("provider_url"), m.param_str("provider_key"))
            else {
                continue;
            };
            let algs = inner
                .iter()
                .filter_map(|b| match b {
                    Bare::Token(t) if t == "ES256" || t == "RS256" => Some(t.clone()),
                    _ => None,
                })
                .collect();
            out.push(Registration {
                algs,
                path: path.to_owned(),
                challenge: challenge.map(str::to_owned),
                authorization: authorization.map(str::to_owned),
                provider_session_id: psid.map(str::to_owned),
                provider_url: purl.map(str::to_owned),
                provider_key: pkey.map(str::to_owned),
            });
        }
    }
    out
}

/// The `(challenge, session id)` pairs of `Secure-Session-Challenge` (§8.7); members without a
/// string `id` are skipped.
pub(crate) fn parse_challenges(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for value in headers.get_all(SECURE_SESSION_CHALLENGE) {
        let Some(list) = value.to_str().ok().and_then(parse_list) else { continue };
        for m in list {
            if let (Some(Bare::Str(challenge)), Some(Some(id))) = (&m.item, m.param_str("id")) {
                out.push((challenge.clone(), id.to_owned()));
            }
        }
    }
    out
}

// ----- Session instructions (§9.6) --------------------------------------------------------------

/// A bound cookie: the attributes of the cookie the server sets (§9.8).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Credential {
    pub name: String,
    domain: Option<String>,
    path: Option<String>,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    partitioned: bool,
}

impl Credential {
    pub(crate) fn parse(name: &str, attributes: &str) -> Credential {
        let mut c = Credential {
            name: name.to_owned(),
            domain: None,
            path: None,
            secure: false,
            http_only: false,
            same_site: SameSite::Unspecified,
            partitioned: false,
        };
        for av in attributes.split(';') {
            let (key, val) = match av.split_once('=') {
                Some((k, v)) => (k.trim(), v.trim()),
                None => (av.trim(), ""),
            };
            if key.eq_ignore_ascii_case("domain") {
                let d = val.strip_prefix('.').unwrap_or(val).to_ascii_lowercase();
                c.domain = (!d.is_empty()).then_some(d);
            } else if key.eq_ignore_ascii_case("path") {
                c.path = val.starts_with('/').then(|| val.to_owned());
            } else if key.eq_ignore_ascii_case("secure") {
                c.secure = true;
            } else if key.eq_ignore_ascii_case("httponly") {
                c.http_only = true;
            } else if key.eq_ignore_ascii_case("partitioned") {
                c.partitioned = true;
            } else if key.eq_ignore_ascii_case("samesite") {
                c.same_site = match val.to_ascii_lowercase().as_str() {
                    "strict" => SameSite::Strict,
                    "lax" => SameSite::Lax,
                    "none" => SameSite::None,
                    _ => SameSite::Unspecified,
                };
            }
        }
        c
    }

    fn effective_path(&self, from: &Url) -> String {
        self.path.clone().unwrap_or_else(|| cookies::default_path(from))
    }

    /// Whether `c` is this credential's cookie (§8.6: name, Domain, Path, Secure, HttpOnly, SameSite
    /// and not partitioned; Expires and Max-Age do not count). `from` is the URL that gave the
    /// instructions, which the attributes the credential leaves out default to.
    pub(crate) fn matches(&self, c: &Cookie, from: &Url) -> bool {
        c.name == self.name
            && c.partition_key.is_none()
            && c.secure == self.secure
            && c.http_only == self.http_only
            && c.same_site == self.same_site
            && match &self.domain {
                Some(d) => !c.host_only && c.domain == *d,
                None => c.host_only && from.host_str() == Some(c.domain.as_str()),
            }
            && c.path == self.effective_path(from)
    }

    /// Whether a cookie with these attributes would be attached to a request for `url` in `ctx`.
    fn applies(&self, url: &Url, ctx: SiteContext, from: &Url) -> bool {
        let Some(host) = url.host_str() else { return false };
        (match &self.domain {
            Some(d) => cookies::domain_matches(host, d),
            None => from.host_str() == Some(host),
        }) && cookies::path_match(url.path(), &self.effective_path(from))
            && (!self.secure || cookies::is_trustworthy(url))
            && same_site_allows(self.same_site, ctx)
    }

    /// Whether a response from `url` in `ctx` could set this cookie (§8.7, §8.9).
    pub(crate) fn settable(&self, url: &Url, ctx: SiteContext) -> bool {
        let Some(host) = url.host_str() else { return false };
        self.domain.as_deref().is_none_or(|d| cookies::domain_matches(host, d))
            && (!self.secure || cookies::is_trustworthy(url))
            && (self.same_site == SameSite::None || ctx != SiteContext::CrossSite)
    }
}

fn same_site_allows(same_site: SameSite, ctx: SiteContext) -> bool {
    matches!(
        (ctx, same_site),
        (SiteContext::SameSite, _)
            | (_, SameSite::None)
            | (SiteContext::CrossSiteTopLevelSafe, SameSite::Lax | SameSite::Unspecified)
    )
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rule {
    pub include: bool,
    pub domain: String,
    pub path: String,
}

impl Rule {
    /// §8.4 for the domain, §8.2 for the path.
    fn matches(&self, host: &str, path: &str) -> bool {
        let domain_ok = if self.domain == "*" {
            true
        } else if let Some(rest) = self.domain.strip_prefix('*') {
            self.domain.starts_with("*.") && host.ends_with(rest)
        } else {
            host == self.domain
        };
        domain_ok
            && (path == self.path
                || (self.path.ends_with('/') && path.starts_with(self.path.as_str()))
                || path.strip_prefix(self.path.as_str()).is_some_and(|rest| rest.starts_with('/')))
    }
}

/// The instructions JSON after the shape checks of §9.6-9.9.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub id: String,
    pub keep_going: bool,
    refresh_url: Option<String>,
    origin: Option<String>,
    include_site: bool,
    rules: Vec<Rule>,
    credentials: Vec<Credential>,
    initiators: Vec<String>,
}

pub(crate) fn parse_instructions(body: &[u8]) -> Option<Parsed> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    let o = v.as_object()?;
    let keep_going = match o.get("continue") {
        None => true,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(_) => return None,
    };
    if !keep_going {
        let id = o.get("session_identifier").and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        return Some(Parsed { id, keep_going, ..Parsed::default() });
    }
    // Visible ASCII, at most 256 bytes: the identifier goes back in a request header.
    let id = o
        .get("session_identifier")?
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| (0x21..=0x7e).contains(&b)))?
        .to_owned();
    let refresh_url = match o.get("refresh_url") {
        None => None,
        Some(v) => Some(v.as_str()?.to_owned()),
    };
    let scope = o.get("scope")?.as_object()?;
    let origin = match scope.get("origin") {
        None => None,
        // The test servers (and Chrome's) send "" for "the origin of the instructions".
        Some(v) => Some(v.as_str()?.to_owned()).filter(|s| !s.is_empty()),
    };
    let include_site = scope.get("include_site")?.as_bool()?;
    let mut rules = Vec::new();
    if let Some(list) = scope.get("scope_specification") {
        for item in list.as_array()? {
            let item = item.as_object()?;
            let include = match item.get("type")?.as_str()? {
                "include" => true,
                "exclude" => false,
                _ => return None,
            };
            let text = |key: &str, default: &str| match item.get(key) {
                None => Some(default.to_owned()),
                Some(v) => v.as_str().map(str::to_owned),
            };
            let (domain, path) = (text("domain", "*")?.to_ascii_lowercase(), text("path", "/")?);
            // A path that does not start with "/" would match every path (or none); a wildcard is the whole
            // domain or "*." and a name (§8.4).
            let domain_ok = domain == "*"
                || (match domain.strip_prefix("*.") {
                    Some(rest) => !rest.is_empty() && !rest.contains('*'),
                    None => !domain.is_empty() && !domain.contains('*'),
                });
            if !path.starts_with('/') || !domain_ok {
                return None;
            }
            rules.push(Rule { include, domain, path });
        }
    }
    let mut credentials = Vec::new();
    for item in o.get("credentials")?.as_array()? {
        let item = item.as_object()?;
        if item.get("type")?.as_str()? != "cookie" {
            return None;
        }
        let name = item.get("name")?.as_str().filter(|n| !n.is_empty())?;
        let attributes = match item.get("attributes") {
            None => "",
            Some(v) => v.as_str()?,
        };
        credentials.push(Credential::parse(name, attributes));
    }
    let mut initiators = Vec::new();
    if let Some(list) = o.get("allowed_refresh_initiators") {
        for item in list.as_array()? {
            initiators.push(item.as_str()?.to_ascii_lowercase());
        }
    }
    Some(Parsed { id, keep_going, refresh_url, origin, include_site, rules, credentials, initiators })
}

/// What the validation of §8.9 resolved.
pub(crate) struct Resolved {
    pub scope_origin: Url,
    pub refresh_url: Url,
    /// A registration from a subdomain claiming the whole site: the scope origin's
    /// `/.well-known/device-bound-sessions` must allow the destination first.
    pub needs_well_known: bool,
}

pub(crate) fn same_site(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && match (a.host_str(), b.host_str()) {
            (Some(x), Some(y)) => cookies::site_of(x) == cookies::site_of(y),
            _ => false,
        }
}

/// §8.9 steps 1-8 for instructions that came from `dest`; `known_id` is the id of the session being
/// refreshed. `None`: the instructions are invalid.
pub(crate) fn validate(p: &Parsed, dest: &Url, known_id: Option<&str>) -> Option<Resolved> {
    if !p.keep_going || known_id.is_some_and(|k| k != p.id) {
        return None;
    }
    let dest_origin = Url::parse(&dest.origin().ascii_serialization()).ok()?;
    let scope_origin = match &p.origin {
        Some(o) => Url::parse(o).ok()?,
        None => dest_origin,
    };
    if !matches!(scope_origin.scheme(), "http" | "https") || scope_origin.host_str().is_none() || !same_site(&scope_origin, dest) {
        return None;
    }
    let mut refresh_url = match &p.refresh_url {
        Some(r) => dest.join(r).ok()?,
        None => dest.clone(),
    };
    refresh_url.set_fragment(None);
    if !cookies::is_trustworthy(&refresh_url) || !same_site(&refresh_url, dest) {
        return None;
    }
    if p.credentials.iter().any(|c| c.partitioned) {
        return None;
    }
    let mut needs_well_known = false;
    if p.include_site {
        let dest_host = dest.host_str()?;
        if scope_origin.host_str()? != cookies::site_of(dest_host) {
            return None;
        }
        needs_well_known = known_id.is_none() && dest_host != scope_origin.host_str()?;
    }
    Some(Resolved { scope_origin, refresh_url, needs_well_known })
}

// ----- Sessions ---------------------------------------------------------------------------------

pub(crate) struct Session {
    /// The registrable domain the session lives under.
    pub site: String,
    pub id: String,
    pub key: Arc<dyn SessionKey>,
    pub refresh_url: Url,
    scope_origin: Url,
    include_site: bool,
    rules: Vec<Rule>,
    pub credentials: Vec<Credential>,
    initiators: Vec<String>,
    /// The URL the instructions came from: the host and path attributes the credentials omit.
    from: Url,
    /// The newest challenge the server pushed for the session; one proof uses it.
    pub challenge: Option<String>,
    /// A refresh of this session is in flight: requests that need it wait for that one.
    refreshing: bool,
    /// Refreshes that failed in a row, and when the next one may start (a server that does not
    /// answer, or answers with an error, is not asked again for every request).
    failures: u32,
    retry_after: Option<std::time::Instant>,
    created_at: std::time::Instant,
}

/// Snapshot of a Device Bound Session exposed to `DeviceBoundSessionRegistrationObserver`.
#[derive(Clone, Debug)]
pub struct DbscObservedSession {
    pub site: String,
    pub id: String,
    pub scope_origin: Url,
    pub include_site: bool,
    pub refresh_url: Url,
    pub creation_time_ms: f64,
}

impl DbscObservedSession {
    /// Whether a document at `doc_url` is within this session's observable scope.
    pub fn visible_to(&self, doc_url: &Url) -> bool {
        if self.include_site {
            same_site(doc_url, &self.scope_origin)
        } else {
            crate::cors::same_origin(doc_url, &self.scope_origin)
        }
    }
}

pub(crate) fn build_session(
    p: Parsed,
    r: Resolved,
    dest: &Url,
    key: Arc<dyn SessionKey>,
    challenge: Option<String>,
) -> Option<Session> {
    Some(Session {
        site: cookies::site_of(dest.host_str()?).to_owned(),
        id: p.id,
        key,
        refresh_url: r.refresh_url,
        scope_origin: r.scope_origin,
        include_site: p.include_site,
        rules: p.rules,
        credentials: p.credentials,
        initiators: p.initiators,
        from: dest.clone(),
        challenge,
        refreshing: false,
        failures: 0,
        retry_after: None,
        created_at: std::time::Instant::now(),
    })
}

impl Session {
    pub(crate) fn observed(&self, epoch: std::time::Instant) -> DbscObservedSession {
        let creation_time_ms =
            (self.created_at.saturating_duration_since(epoch).as_secs_f64() * 1000.0).max(0.001);
        DbscObservedSession {
            site: self.site.clone(),
            id: self.id.clone(),
            scope_origin: self.scope_origin.clone(),
            include_site: self.include_site,
            refresh_url: self.refresh_url.clone(),
            creation_time_ms,
        }
    }

    /// A refresh's instructions replace the configuration; the key, the id and the site stay.
    ///
    /// The scope may narrow but not widen: a refresh went through none of the registration's checks
    /// (the `.well-known` of a subdomain's registration), so a new scope origin, or `include_site`
    /// going from false to true, is not taken and the session keeps the scope it was authorized for.
    pub(crate) fn reconfigure(&mut self, p: Parsed, r: Resolved, from: &Url) {
        self.refresh_url = r.refresh_url;
        if crate::cors::same_origin(&self.scope_origin, &r.scope_origin) && (self.include_site || !p.include_site) {
            self.include_site = p.include_site;
            self.rules = p.rules;
        }
        self.credentials = p.credentials;
        self.initiators = p.initiators;
        self.from = from.clone();
    }
}

/// A refresh request is first-party to the session's site (see `Io::dbsc_post`): its initiator is the
/// endpoint's own origin and top-level site, and nothing above it is cross-site.
pub(crate) fn make_first_party(r: &mut crate::request::Request, url: &Url) {
    r.origin = Some(url.origin().ascii_serialization());
    r.top_level_site = cookies::partition_key(url);
    r.cross_site_ancestor = false;
    r.initiator_origin = None;
    // The requester's third-party cookie rules are about its own embedding, not about a first-party request
    // to the session's site.
    r.defaults.cookie_blocking = None;
}

/// Who started a request, for §8.3. `origin` is the request's own origin (a subresource's or a form
/// POST's), `initiator` the origin of the document that started a navigation, each with its parse;
/// `nested` says the request is a frame's navigation. The browser itself is only a top-level
/// navigation nobody started: a frame's load that names no initiator is an opaque one, never the
/// browser (a page could otherwise load a cross-site URL into a frame to make its refresh run).
pub(crate) fn initiator_of<'a>(
    origin: Option<&str>,
    origin_url: Option<&'a Url>,
    initiator: Option<&str>,
    initiator_url: Option<&'a Url>,
    nested: bool,
) -> Initiator<'a> {
    let named = |has: bool, url: Option<&'a Url>| {
        has.then(|| url.filter(|u| u.host_str().is_some()).map_or(Initiator::Opaque, Initiator::Origin))
    };
    named(origin.is_some(), origin_url)
        .or_else(|| named(initiator.is_some(), initiator_url))
        .unwrap_or(if nested { Initiator::Opaque } else { Initiator::Browser })
}

/// Who started a request, for §8.3.
pub(crate) enum Initiator<'a> {
    /// The browser itself (a typed or automated navigation).
    Browser,
    /// An opaque origin.
    Opaque,
    Origin(&'a Url),
}

impl Session {
    /// §8.2.
    fn in_scope(&self, url: &Url) -> bool {
        let mut target = url.clone();
        target.set_fragment(None);
        if target == self.refresh_url {
            return false;
        }
        let inside = if self.include_site {
            same_site(url, &self.scope_origin)
        } else {
            crate::cors::same_origin(url, &self.scope_origin)
        };
        if !inside {
            return false;
        }
        let host = url.host_str().unwrap_or_default();
        self.rules.iter().rev().find(|r| r.matches(host, url.path())).is_none_or(|r| r.include)
    }

    /// §8.3.
    fn allows(&self, initiator: &Initiator<'_>) -> bool {
        let origin = match initiator {
            Initiator::Browser => return true,
            Initiator::Opaque => return false,
            Initiator::Origin(o) => o,
        };
        let inside = if self.include_site {
            same_site(origin, &self.scope_origin)
        } else {
            crate::cors::same_origin(origin, &self.scope_origin)
        };
        inside || {
            let host = origin.host_str().unwrap_or_default();
            self.initiators.iter().any(|p| {
                p == "*" || (p.starts_with("*.") && host.ends_with(&p[1..])) || p == host
            })
        }
    }

    /// §8.6: a credential whose cookie belongs on this request is not there.
    fn missing_credential(&self, url: &Url, jar: &mut CookieJar, ctx: SiteContext, ancestor: bool, partition: Option<&str>) -> bool {
        let now = cookies::now_secs();
        let mut applicable = self.credentials.iter().filter(|c| c.applies(url, ctx, &self.from)).peekable();
        if applicable.peek().is_none() {
            return false;
        }
        let sent = jar.matching_partition(url, cookies::Access::Http, ctx, now, partition, ancestor);
        applicable.any(|c| !sent.iter().any(|cookie| c.matches(cookie, &self.from)))
    }
}

/// A session to refresh, copied out of the store so no lock is held while its request runs.
pub(crate) struct Due {
    pub site: String,
    pub id: String,
    pub key: Arc<dyn SessionKey>,
    pub refresh_url: Url,
    pub challenge: Option<String>,
}

/// What a request that lacks a bound cookie does about it.
pub(crate) enum Pick {
    /// Refresh this session now.
    Refresh(Due),
    /// Another request is refreshing the session it needs: wait for it.
    Wait,
}

#[derive(Default)]
pub(crate) struct State {
    pub sessions: Vec<Session>,
    pub keys: Option<Arc<dyn KeyFactory>>,
    /// Registrations allowed per site: (site, tokens left, when it was counted), the newest 64 sites.
    rate: Vec<(String, f64, std::time::Instant)>,
}

/// Sessions one site may hold, and all sites together.
pub(crate) const MAX_SESSIONS_PER_SITE: usize = 8;
pub(crate) const MAX_SESSIONS: usize = 128;
/// Registrations one site may start in a burst, refilled at one a second.
const REGISTRATION_BURST: f64 = 8.0;
/// Registration list members acted on per response.
pub(crate) const MAX_REGISTRATIONS_PER_RESPONSE: usize = 8;

/// How a refresh ended, for the backoff.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Outcome {
    Ok,
    /// No answer, an error, or an answer the session did not survive with.
    Failed,
    /// HTTP 429 from the refresh endpoint: keeps the session and retries once before backoff.
    RateLimited,
    /// The server answered well and the bound cookie is still missing from the request.
    NoCookie,
}

impl State {
    /// §8.5: the first session of `url`'s site that is in scope, allows the initiator, is not in
    /// `deferred` and lacks a credential cookie.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn due(
        &mut self,
        url: &Url,
        initiator: &Initiator<'_>,
        jar: &mut CookieJar,
        ctx: SiteContext,
        ancestor: bool,
        partition: Option<&str>,
        deferred: &[(String, String)],
    ) -> Option<Pick> {
        let site = cookies::site_of(url.host_str()?);
        let now = std::time::Instant::now();
        let s = self
            .sessions
            .iter_mut()
            .filter(|s| s.site == site && !deferred.iter().any(|(d, id)| *d == s.site && *id == s.id))
            .filter(|s| s.retry_after.is_none_or(|t| t <= now))
            .find(|s| s.in_scope(url) && s.allows(initiator) && s.missing_credential(url, jar, ctx, ancestor, partition))?;
        if s.refreshing {
            return Some(Pick::Wait);
        }
        s.refreshing = true;
        Some(Pick::Refresh(Due {
            site: s.site.clone(),
            id: s.id.clone(),
            key: s.key.clone(),
            refresh_url: s.refresh_url.clone(),
            challenge: s.challenge.take(),
        }))
    }

    /// Session IDs of `url`'s site that are in scope, allow `initiator`, lack a credential cookie,
    /// and are currently in backoff (`retry_after > now`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn skipped_in_backoff(
        &self,
        url: &Url,
        initiator: &Initiator<'_>,
        jar: &mut CookieJar,
        ctx: SiteContext,
        ancestor: bool,
        partition: Option<&str>,
    ) -> Vec<String> {
        let Some(site) = url.host_str().map(cookies::site_of) else {
            return Vec::new();
        };
        let now = std::time::Instant::now();
        self.sessions
            .iter()
            .filter(|s| s.site == site && s.retry_after.is_some_and(|t| t > now))
            .filter(|s| s.in_scope(url) && s.allows(initiator) && s.missing_credential(url, jar, ctx, ancestor, partition))
            .map(|s| s.id.clone())
            .collect()
    }

    /// A refresh ended: `ok` when the server accepted it. A failure delays the next one, 2 s doubling
    /// to a minute, so a server that never answers costs the requests of that interval nothing.
    pub(crate) fn refreshed(&mut self, site: &str, id: &str, outcome: Outcome) {
        if let Some(s) = self.find(site, id) {
            s.refreshing = false;
            if outcome == Outcome::Ok {
                s.failures = 0;
                s.retry_after = None;
            } else {
                s.failures = s.failures.saturating_add(1);
                // A refresh that worked but left the cookie missing is tried once more at once (the
                // request may have raced another change), then backs off like a failed one.
                let secs = if (outcome == Outcome::NoCookie && s.failures < 2)
                    || (outcome == Outcome::RateLimited && s.failures < 3)
                {
                    0
                } else {
                    1u64 << s.failures.min(6)
                };
                s.retry_after = (secs > 0).then(|| std::time::Instant::now() + std::time::Duration::from_secs(secs.min(60)));
            }
        }
    }

    /// Whether the session still lacks a bound cookie for this request (after a refresh).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn still_missing(
        &self,
        site: &str,
        id: &str,
        url: &Url,
        jar: &mut CookieJar,
        ctx: SiteContext,
        ancestor: bool,
        partition: Option<&str>,
    ) -> bool {
        self.sessions
            .iter()
            .find(|s| s.site == site && s.id == id)
            .is_some_and(|s| s.missing_credential(url, jar, ctx, ancestor, partition))
    }

    /// Room for a session of `site`: its oldest one makes way when the site is at its cap, and a new
    /// site is refused at the global cap (one site cannot push another's sessions out).
    pub(crate) fn make_room(&mut self, site: &str, id: &str) -> bool {
        if self.sessions.iter().any(|s| s.site == site && s.id == id) {
            return true;
        }
        // The global cap first: a refused registration must not have cost the site a session. At its own
        // cap a site replaces its oldest session, which leaves the total as it is.
        let at_site_cap = self.sessions.iter().filter(|s| s.site == site).count() >= MAX_SESSIONS_PER_SITE;
        if !at_site_cap && self.sessions.len() >= MAX_SESSIONS {
            return false;
        }
        if at_site_cap {
            if let Some(i) = self.sessions.iter().position(|s| s.site == site) {
                self.sessions.remove(i);
            }
        }
        true
    }

    /// A registration for `site` may start (a token bucket per site: 8 at once, then one a second).
    pub(crate) fn allow_registration(&mut self, site: &str) -> bool {
        let now = std::time::Instant::now();
        let i = match self.rate.iter().position(|(s, _, _)| s == site) {
            Some(i) => i,
            None => {
                if self.rate.len() >= 64 {
                    self.rate.remove(0);
                }
                self.rate.push((site.to_owned(), REGISTRATION_BURST, now));
                self.rate.len() - 1
            }
        };
        let (_, tokens, at) = &mut self.rate[i];
        *tokens = (*tokens + now.saturating_duration_since(*at).as_secs_f64()).min(REGISTRATION_BURST);
        *at = now;
        if *tokens >= 1.0 {
            *tokens -= 1.0;
            true
        } else {
            false
        }
    }

    pub(crate) fn find(&mut self, site: &str, id: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.site == site && s.id == id)
    }

    /// Stores a session, replacing the one with its site and id.
    pub(crate) fn put(&mut self, session: Session) {
        match self.sessions.iter().position(|s| s.site == session.site && s.id == session.id) {
            Some(i) => self.sessions[i] = session,
            None => self.sessions.push(session),
        }
    }

    pub(crate) fn end(&mut self, site: &str, id: &str) {
        self.sessions.retain(|s| !(s.site == site && s.id == id));
    }

    /// `Clear-Site-Data "cookies"`: every session of the site goes, along with its burst bucket.
    pub(crate) fn end_site(&mut self, site: &str) {
        self.sessions.retain(|s| s.site != site);
        self.rate.retain(|(s, _, _)| s != site);
    }

    /// `Clear-Site-Data "storage"`: the sessions whose scope is this origin go.
    pub(crate) fn end_origin(&mut self, origin: &Url) {
        self.sessions.retain(|s| !crate::cors::same_origin(&s.scope_origin, origin));
    }

    /// The provider session of a federated registration (§11.6): its key.
    pub(crate) fn provider_key(&self, provider_url: &Url, id: &str, thumbprint_wanted: &str) -> Option<Arc<dyn SessionKey>> {
        let site = cookies::site_of(provider_url.host_str()?);
        let s = self.sessions.iter().find(|s| s.site == site && s.id == id)?;
        (crate::cors::same_origin(&s.scope_origin, provider_url) && thumbprint(&*s.key) == thumbprint_wanted)
            .then(|| s.key.clone())
    }

    /// §8.7: caches the challenges of a response from `url` for sessions that could have had a
    /// cookie set by it.
    pub(crate) fn cache_challenges(&mut self, url: &Url, ctx: SiteContext, headers: &HeaderMap) {
        let Some(host) = url.host_str() else { return };
        let site = cookies::site_of(host).to_owned();
        for (challenge, id) in parse_challenges(headers) {
            if let Some(s) = self.find(&site, &id) {
                if s.credentials.iter().any(|c| c.settable(url, ctx)) {
                    s.challenge = Some(challenge);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    impl SessionKey for Fake {
        fn alg(&self) -> &'static str {
            "RS256"
        }
        fn jwk(&self) -> Vec<(&'static str, String)> {
            vec![("kty", "RSA".into()), ("n", "bm4".into()), ("e", "AQAB".into())]
        }
        fn sign(&self, data: &[u8]) -> Option<Vec<u8>> {
            Some(data.iter().rev().copied().take(4).collect())
        }
    }

    fn header(name: HeaderName, value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.append(name, value.parse().unwrap());
        h
    }

    #[test]
    fn registrations_parse_as_a_list() {
        let h = header(
            SECURE_SESSION_REGISTRATION,
            r#"(RS256 ES256 foo);path="/a b";challenge="c\"x", (ES256);path="/r";authorization="auth", garbage, (RS256)"#,
        );
        // `garbage` is a plain item and `(RS256)` has no path: both are skipped, the list is kept.
        let regs = parse_registrations(&h);
        assert_eq!(regs.len(), 2);
        assert_eq!(regs[0].algs, ["RS256", "ES256"]);
        assert_eq!(regs[0].path, "/a b");
        assert_eq!(regs[0].challenge.as_deref(), Some("c\"x"));
        assert_eq!(regs[1].algs, ["ES256"]);
        assert_eq!(regs[1].authorization.as_deref(), Some("auth"));
        // Not a list at all.
        assert!(parse_registrations(&header(SECURE_SESSION_REGISTRATION, "(RS256;path=")).is_empty());
        // A non-string path drops the member.
        assert!(parse_registrations(&header(SECURE_SESSION_REGISTRATION, "(RS256);path=a")).is_empty());
    }

    #[test]
    fn challenges_need_an_id() {
        let h = header(SECURE_SESSION_CHALLENGE, r#""one";id="0", "two", "three";id="2""#);
        assert_eq!(parse_challenges(&h), [("one".to_owned(), "0".to_owned()), ("three".to_owned(), "2".to_owned())]);
    }

    #[test]
    fn jwt_has_the_claims_and_the_key_only_at_registration() {
        use base64::Engine as _;
        let dec = |s: &str| -> serde_json::Value {
            serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap()).unwrap()
        };
        let jwt = make_jwt(&Fake, true, "https://a.test/r", Some("ch"), Some("az"), None, 7).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let (h, p) = (dec(parts[0]), dec(parts[1]));
        assert_eq!(h["typ"], "dbsc+jwt");
        assert_eq!(h["alg"], "RS256");
        assert_eq!(h["jwk"]["kty"], "RSA");
        assert_eq!((p["aud"].as_str(), p["jti"].as_str(), p["authorization"].as_str()), (Some("https://a.test/r"), Some("ch"), Some("az")));
        assert!(p.get("sub").is_none());
        let refresh = make_jwt(&Fake, false, "https://a.test/f", Some("c2"), None, Some("s1"), 8).unwrap();
        let (h, p) = (dec(refresh.split('.').next().unwrap()), dec(refresh.split('.').nth(1).unwrap()));
        assert!(h.get("jwk").is_none());
        assert_eq!(p["sub"], "s1");
        // RFC 7638: members in key order, no whitespace.
        assert_eq!(thumbprint(&Fake), b64url(&Sha256::digest(br#"{"e":"AQAB","kty":"RSA","n":"bm4"}"#)));
    }

    const INSTRUCTIONS: &str = r#"{"session_identifier":"7","refresh_url":"/refresh","continue":true,
        "scope":{"origin":"","include_site":true,"scope_specification":[
            {"type":"exclude","domain":"a.test","path":"/private"},
            {"type":"include","domain":"a.test","path":"/private/open"}]},
        "credentials":[{"type":"cookie","name":"auth","attributes":"Domain=a.test; Path=/; Secure; SameSite=None"}],
        "allowed_refresh_initiators":["*.partner.test","other.test"]}"#;

    fn session(body: &str) -> Session {
        let dest = Url::parse("https://a.test/register").unwrap();
        let p = parse_instructions(body.as_bytes()).unwrap();
        let r = validate(&p, &dest, None).unwrap();
        assert!(!r.needs_well_known);
        build_session(p, r, &dest, Arc::new(Fake), None).unwrap()
    }

    #[test]
    fn scope_rules_run_last_to_first_and_exclude_the_refresh_url() {
        let s = session(INSTRUCTIONS);
        assert_eq!(s.site, "a.test");
        let url = |p: &str| Url::parse(&format!("https://www.a.test{p}")).unwrap();
        assert!(s.in_scope(&url("/x")));
        // A subdomain is in the site, but the rules name a.test only.
        assert!(s.in_scope(&url("/private/y")));
        assert!(s.in_scope(&Url::parse("https://a.test/private/open/x").unwrap()));
        assert!(!s.in_scope(&Url::parse("https://a.test/private/y").unwrap()));
        assert!(!s.in_scope(&Url::parse("https://a.test/private").unwrap()));
        assert!(s.in_scope(&Url::parse("https://a.test/privateer").unwrap()));
        assert!(!s.in_scope(&Url::parse("https://a.test/refresh#frag").unwrap()));
        assert!(!s.in_scope(&Url::parse("https://b.test/").unwrap()));
    }

    #[test]
    fn initiators_follow_the_scope_and_the_allow_list() {
        let s = session(INSTRUCTIONS);
        let o = |u: &str| Url::parse(u).unwrap();
        assert!(s.allows(&Initiator::Browser));
        assert!(!s.allows(&Initiator::Opaque));
        assert!(s.allows(&Initiator::Origin(&o("https://sub.a.test"))));
        assert!(s.allows(&Initiator::Origin(&o("https://x.partner.test"))));
        assert!(!s.allows(&Initiator::Origin(&o("https://partner.test"))));
        assert!(s.allows(&Initiator::Origin(&o("https://other.test:8443"))));
        assert!(!s.allows(&Initiator::Origin(&o("https://evil.test"))));
    }

    #[test]
    fn credentials_match_attributes_but_not_lifetimes() {
        let from = Url::parse("https://a.test/dir/register").unwrap();
        let mut jar = CookieJar::new();
        let url = Url::parse("https://a.test/dir/x").unwrap();
        let cred = Credential::parse("auth", "Domain=a.test; Path=/dir; Max-Age=5");
        let now = cookies::now_secs();
        let has = |jar: &CookieJar, cred: &Credential| jar.all().iter().any(|c| cred.matches(c, &from));
        let header = "auth=1; Domain=a.test; Path=/dir; Expires=Wed, 01 Jan 2200 00:00:00 GMT";
        assert!(jar.set_from_header(&url, header, cookies::Access::Http, now));
        assert!(has(&jar, &cred));
        jar.clear();
        assert!(jar.set_from_header(&url, "auth=1; Domain=a.test; Path=/dir; HttpOnly", cookies::Access::Http, now));
        assert!(!has(&jar, &cred));
        jar.clear();
        // No attributes: host-only on the instructions' host, the default path of its URL.
        let bare = Credential::parse("auth", "");
        assert!(jar.set_from_header(&from, "auth=1", cookies::Access::Http, now));
        assert!(has(&jar, &bare));
    }

    #[test]
    fn missing_credentials_are_only_wanted_where_the_cookie_applies() {
        let s = session(INSTRUCTIONS);
        let url = Url::parse("https://a.test/page").unwrap();
        let mut jar = CookieJar::new();
        let ctx = SiteContext::SameSite;
        assert!(s.missing_credential(&url, &mut jar, ctx, false, None));
        assert!(jar.set_from_header(&url, "auth=1; Domain=a.test; Path=/; Secure; SameSite=None", cookies::Access::Http, cookies::now_secs()));
        assert!(!s.missing_credential(&url, &mut jar, ctx, false, None));
        // A lookalike with another SameSite does not stand in for it.
        jar.clear();
        assert!(jar.set_from_header(&url, "auth=1; Domain=a.test; Path=/; Secure; SameSite=Lax", cookies::Access::Http, cookies::now_secs()));
        assert!(s.missing_credential(&url, &mut jar, ctx, false, None));
        // Plain http: the Secure cookie is not sent there, so nothing is missing.
        let plain = Url::parse("http://a.test/page").unwrap();
        assert!(!s.missing_credential(&plain, &mut jar, ctx, false, None));
    }

    #[test]
    fn instructions_are_validated() {
        let dest = Url::parse("https://www.a.test/register").unwrap();
        // include_site from a subdomain needs the well-known.
        let p = parse_instructions(INSTRUCTIONS.replace(r#""origin":"""#, r#""origin":"https://a.test""#).as_bytes()).unwrap();
        assert!(validate(&p, &dest, None).unwrap().needs_well_known);
        assert!(!validate(&p, &dest, Some("7")).unwrap().needs_well_known);
        assert!(validate(&p, &dest, Some("8")).is_none());
        // The scope origin must be the registrable domain for include_site.
        let p = parse_instructions(INSTRUCTIONS.replace(r#""origin":"""#, r#""origin":"https://www.a.test""#).as_bytes()).unwrap();
        assert!(validate(&p, &dest, None).is_none());
        // Another site, a partitioned credential, `continue: false`, and nonsense.
        let p = parse_instructions(INSTRUCTIONS.replace(r#""origin":"""#, r#""origin":"https://b.test""#).as_bytes()).unwrap();
        assert!(validate(&p, &dest, None).is_none());
        let p = parse_instructions(INSTRUCTIONS.replace("SameSite=None", "Partitioned").as_bytes()).unwrap();
        assert!(validate(&p, &dest, None).is_none());
        assert!(!parse_instructions(br#"{"session_identifier":"7","continue":false}"#).unwrap().keep_going);
        assert!(parse_instructions(b"").is_none());
        assert!(parse_instructions(br#"{"session_identifier":"7"}"#).is_none());
        // Plain http refresh endpoints are refused.
        let p = parse_instructions(INSTRUCTIONS.replace("/refresh", "http://www.a.test/refresh").as_bytes()).unwrap();
        assert!(validate(&p, &dest, None).is_none());
    }

    #[test]
    fn challenges_are_cached_only_where_a_credential_could_be_set() {
        let mut st = State::default();
        let mut s = session(INSTRUCTIONS);
        s.id = "7".into();
        st.put(s);
        let url = Url::parse("https://a.test/c").unwrap();
        let h = header(SECURE_SESSION_CHALLENGE, r#""early";id="7""#);
        st.cache_challenges(&url, SiteContext::SameSite, &h);
        assert_eq!(st.find("a.test", "7").unwrap().challenge.as_deref(), Some("early"));
        st.find("a.test", "7").unwrap().challenge = None;
        // SameSite=None; Secure is settable cross-site over https only.
        st.cache_challenges(&url, SiteContext::CrossSite, &h);
        assert!(st.find("a.test", "7").unwrap().challenge.is_some());
        st.find("a.test", "7").unwrap().challenge = None;
        st.cache_challenges(&Url::parse("http://a.test/c").unwrap(), SiteContext::SameSite, &h);
        assert!(st.find("a.test", "7").unwrap().challenge.is_none());
        st.end_origin(&Url::parse("https://a.test/").unwrap());
        assert!(st.sessions.is_empty());
    }

    #[test]
    fn a_frames_load_is_never_the_browsers() {
        let page = Url::parse("https://evil.test").unwrap();
        let o = |v: &Initiator<'_>| match v {
            Initiator::Browser => "browser".to_owned(),
            Initiator::Opaque => "opaque".to_owned(),
            Initiator::Origin(u) => u.as_str().to_owned(),
        };
        // Typed or automated top-level navigation: the browser.
        assert_eq!(o(&initiator_of(None, None, None, None, false)), "browser");
        // A top-level navigation a page started, a frame's load its embedder started, a subresource its own origin.
        assert_eq!(o(&initiator_of(None, None, Some("https://evil.test"), Some(&page), false)), "https://evil.test/");
        assert_eq!(o(&initiator_of(None, None, Some("https://evil.test"), Some(&page), true)), "https://evil.test/");
        assert_eq!(o(&initiator_of(Some("https://evil.test"), Some(&page), None, None, false)), "https://evil.test/");
        // A frame's load that names nobody, an opaque origin, or an origin that does not parse: opaque.
        assert_eq!(o(&initiator_of(None, None, None, None, true)), "opaque");
        assert_eq!(o(&initiator_of(None, None, Some("null"), None, false)), "opaque");
        assert_eq!(o(&initiator_of(Some("null"), None, None, None, false)), "opaque");
        // Such an initiator is not in a session's scope and not on its list.
        let s = session(INSTRUCTIONS);
        assert!(!s.allows(&initiator_of(None, None, None, None, true)));
        assert!(!s.allows(&initiator_of(None, None, Some("https://evil.test"), Some(&page), true)));
        assert!(s.allows(&initiator_of(None, None, None, None, false)));
    }

    #[test]
    fn a_refresh_is_first_party_to_the_endpoint() {
        let mut r = crate::request::Request::get(Url::parse("https://a.test/in-scope").unwrap(), crate::request::Destination::Fetch);
        r.origin = Some("https://evil.test".into());
        r.top_level_site = Some("https://evil.test".into());
        r.cross_site_ancestor = true;
        r.initiator_origin = Some("https://evil.test".into());
        let endpoint = Url::parse("https://www.a.test/refresh").unwrap();
        make_first_party(&mut r, &endpoint);
        assert_eq!(r.origin.as_deref(), Some("https://www.a.test"));
        assert_eq!(r.top_level_site.as_deref(), Some("https://a.test"));
        assert!(!r.cross_site_ancestor && r.initiator_origin.is_none());
    }

    #[test]
    fn a_first_party_refresh_ignores_the_requesters_cookie_blocking() {
        let mut r = crate::request::Request::get(Url::parse("https://a.test/x").unwrap(), crate::request::Destination::Fetch);
        r.defaults.cookie_blocking = Some(Arc::new(crate::cookies::CookieBlocking::new(Arc::new(Vec::new()), "https://a.test".into(), None, false, false)));
        make_first_party(&mut r, &Url::parse("https://a.test/refresh").unwrap());
        assert!(r.defaults.cookie_blocking.is_none());
    }

    #[test]
    fn session_ids_are_short_visible_ascii() {
        let with = |id: &str| format!(r#"{{"session_identifier":"{id}","scope":{{"include_site":true}},"credentials":[]}}"#);
        assert!(parse_instructions(with("abc-123").as_bytes()).is_some());
        assert!(parse_instructions(with(&"a".repeat(256)).as_bytes()).is_some());
        assert!(parse_instructions(with(&"a".repeat(257)).as_bytes()).is_none());
        assert!(parse_instructions(with("a b").as_bytes()).is_none());
        assert!(parse_instructions(with(r"caf\u00e9").as_bytes()).is_none());
        assert!(parse_instructions(with(r"a\r\nb").as_bytes()).is_none());
    }

    #[test]
    fn a_refused_registration_costs_nobody_a_session() {
        let mut full = State::default();
        for i in 0..MAX_SESSIONS {
            full.sessions.push(site_session(&format!("s{}.test", i / MAX_SESSIONS_PER_SITE), &i.to_string()));
        }
        let before = full.sessions.len();
        // A site below its cap is refused at the global one and loses nothing; one at its cap replaces its own.
        assert!(!full.make_room("s0.test.other", "n"));
        assert_eq!(full.sessions.len(), before);
        assert!(full.make_room("s0.test", "new"));
        assert_eq!(full.sessions.len(), before - 1);
    }

    fn site_session(site: &str, id: &str) -> Session {
        let body = INSTRUCTIONS.replace("\"7\"", &format!("\"{id}\""));
        let dest = Url::parse(&format!("https://{site}/register")).unwrap();
        let p = parse_instructions(body.replace("a.test", site).as_bytes()).unwrap();
        let r = validate(&p, &dest, None).unwrap();
        build_session(p, r, &dest, Arc::new(Fake), None).unwrap()
    }

    #[test]
    fn a_site_cannot_push_another_sites_sessions_out() {
        let mut st = State::default();
        st.put(site_session("victim.test", "v"));
        for i in 0..40 {
            let s = site_session("evil.test", &i.to_string());
            assert!(st.make_room("evil.test", &s.id));
            st.put(s);
        }
        let evil = st.sessions.iter().filter(|s| s.site == "evil.test").count();
        assert_eq!(evil, MAX_SESSIONS_PER_SITE);
        assert!(st.find("victim.test", "v").is_some());
        // Its oldest went, its newest stayed.
        assert!(st.find("evil.test", "0").is_none() && st.find("evil.test", "39").is_some());
        // At the global cap a new site is refused and nobody is evicted; a known session still updates.
        let mut full = State::default();
        for i in 0..MAX_SESSIONS {
            full.sessions.push(site_session(&format!("s{}.test", i / MAX_SESSIONS_PER_SITE), &i.to_string()));
        }
        assert!(!full.make_room("new.test", "1"));
        assert_eq!(full.sessions.len(), MAX_SESSIONS);
        assert!(full.make_room("s0.test", "0"));
    }

    #[test]
    fn registrations_are_rationed_per_site() {
        let mut st = State::default();
        assert!((0..8).all(|_| st.allow_registration("a.test")));
        assert!(!st.allow_registration("a.test"));
        assert!(st.allow_registration("b.test"));
        let many = (0..20).map(|i| format!("(RS256);path=\"/r{i}\"")).collect::<Vec<_>>().join(", ");
        assert_eq!(parse_registrations(&header(SECURE_SESSION_REGISTRATION, &many)).len(), MAX_REGISTRATIONS_PER_RESPONSE);
    }

    #[test]
    fn refresh_cannot_widen_the_scope() {
        let mut s = session(INSTRUCTIONS.replace("\"include_site\":true", "\"include_site\":false").as_str());
        assert!(!s.include_site);
        let dest = Url::parse("https://a.test/refresh").unwrap();
        let again = |origin: &str, include: bool| {
            let body = INSTRUCTIONS
                .replace("\"origin\":\"\"", &format!("\"origin\":\"{origin}\""))
                .replace("\"include_site\":true", &format!("\"include_site\":{include}"));
            let p = parse_instructions(body.as_bytes()).unwrap();
            let r = validate(&p, &dest, Some("7")).unwrap();
            (p, r)
        };
        // false -> true: not taken. A new scope origin: not taken. Narrowing: taken.
        let (p, r) = again("", true);
        s.reconfigure(p, r, &dest);
        assert!(!s.include_site);
        let (p, r) = again("https://a.test:8443", false);
        s.reconfigure(p, r, &dest);
        assert_eq!(s.scope_origin.as_str(), "https://a.test/");
        let mut wide = session(INSTRUCTIONS);
        assert!(wide.include_site);
        let (p, r) = again("", false);
        wide.reconfigure(p, r, &dest);
        assert!(!wide.include_site);
    }

    #[test]
    fn scope_rules_must_be_well_formed() {
        let rule = |domain: &str, path: &str| {
            let body = INSTRUCTIONS.replace(
                "{\"type\":\"exclude\",\"domain\":\"a.test\",\"path\":\"/private\"}",
                &format!("{{\"type\":\"exclude\",\"domain\":\"{domain}\",\"path\":\"{path}\"}}"),
            );
            parse_instructions(body.as_bytes()).is_some()
        };
        assert!(rule("a.test", "/private") && rule("*", "/") && rule("*.a.test", "/x"));
        assert!(!rule("a.test", "") && !rule("a.test", "private") && !rule("*a.test", "/") && !rule("*.", "/"));
        assert!(!rule("a*.test", "/") && !rule("", "/"));
    }

    #[test]
    fn backoff_follows_the_outcome() {
        let mut st = State::default();
        st.put(session(INSTRUCTIONS));
        let delayed = |st: &mut State| st.find("a.test", "7").unwrap().retry_after.is_some();
        st.find("a.test", "7").unwrap().refreshing = true;
        st.refreshed("a.test", "7", Outcome::NoCookie);
        assert!(!delayed(&mut st), "one refresh that left the cookie missing is tried again at once");
        st.refreshed("a.test", "7", Outcome::NoCookie);
        assert!(delayed(&mut st));
        st.refreshed("a.test", "7", Outcome::Ok);
        assert!(!delayed(&mut st));
        st.refreshed("a.test", "7", Outcome::Failed);
        assert!(delayed(&mut st));
        assert!(!st.find("a.test", "7").unwrap().refreshing);
    }
}
