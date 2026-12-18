//! Fetch `Response`: network responses created by `fetch`, and script-created
//! responses (`new Response`, `Response.error/redirect/json`) with complete
//! in-memory bodies. `response.body` is a byte ReadableStream (streams.js)
//! over the fetch body, delivering bytes as they arrive (see [`BodySource`]).
//! A body given as a ReadableStream stays one; consuming it drains it in JS.
use crate::{
    fetch::{Body, ReadKind},
    headers::{Headers, HeadersData},
};
use bytes::Bytes;
use pyro_js::{ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Persistent, Scope, Value, WeakRealm};
use pyro_net::{Credentials, ResponseHead, ResponseKind};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_RESPONSE: AtomicU64 = AtomicU64::new(1);
const HEADERS: &str = "__lpResponseHeaders";
const SIGNAL: &str = "__lpResponseSignal";
const STREAM: &str = "__lpResponseStream";
/// Where a Response came from; drives `type`/`url`/`status` getters.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Origin {
    Network,
    /// `new Response()`, `Response.json`, `Response.redirect`: type "default".
    Script,
    /// `Response.error()`: type "error", status 0.
    Error,
}

pub struct ResponseData {
    origin: Origin,
    id: IdentityKey,
    realm: WeakRealm,
    body: Rc<Body>,
    used: Rc<Cell<bool>>,
    head: ResponseHead,
    credentials: Credentials,
    /// The body is a script's ReadableStream, kept in the STREAM property.
    script_stream: Cell<bool>,
    /// `body` was read: its source holds this Response's body consumer, since
    /// the stream can outlive the Response.
    source_made: Cell<bool>,
    /// `head.headers` is the list the network gave (not a script's or a cache's).
    native_headers: bool,
    /// Backing headers for script/cache responses, wrapped lazily on first `.headers` access.
    script_headers: Option<HeadersData>,
    /// Pre-redirect request URL for a network response (`None` for script/error responses).
    first_url: Option<String>,
}
impl Drop for ResponseData {
    fn drop(&mut self) {
        if !self.used.get() && !self.source_made.get() {
            self.body.release_consumer();
        }
    }
}
impl ResponseData {
    /// Raw network response header (including non-CORS-safelisted headers like `Referrer-Policy`).
    pub(crate) fn raw_header(&self, name: &str) -> Option<String> {
        let mut out = String::new();
        for (k, v) in &self.head.headers {
            if k.as_str().eq_ignore_ascii_case(name) {
                if let Ok(val) = v.to_str() {
                    if !out.is_empty() {
                        out.push_str(", ");
                    }
                    out.push_str(val);
                }
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

pub struct Response;
impl JsClass for Response {
    const NAME: &'static str = "Response";
    type Data = ResponseData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, a| {
            let init = a.get(1);
            let (status, status_text, headers) = parse_init(s, init)?;
            let body = a.get(0);
            let body = if body.is_null() || body.is_undefined() { None } else { Some(body) };
            if body.is_some() && is_null_body_status(status) {
                return Err(JsError::Type(format!("Response with null body status {status} cannot have a body").into()));
            }
            if let Some(stream) = body.filter(|b| crate::streams::is_stream(s, *b).unwrap_or(false)) {
                let page = crate::target::page_of(s)?;
                if crate::streams::helper(s, &page, "isLocked", &[stream])?.to_bool()
                    || crate::streams::helper(s, &page, "isDisturbed", &[stream])?.to_bool()
                {
                    return Err(JsError::Type("Response body object should not be disturbed or locked".into()));
                }
                let v = construct(s, Some(nt), Origin::Script, status, status_text, headers, Some(Bytes::new()))?;
                return adopt_stream(s, v, stream);
            }
            let (bytes, mime) = match body {
                Some(b) => {
                    let (bytes, mime) = crate::fetch::extract_body(s, b)?;
                    (Some(bytes), mime)
                }
                None => (None, String::new()),
            };
            if !mime.is_empty() && !headers.contains("content-type") {
                headers.append_raw("content-type", &mime);
            }
            let v = construct(s, Some(nt), Origin::Script, status, status_text, headers, bytes)?;
            Ok(v.as_object().expect("wrapper object"))
        });
        def.static_method("error", 0, |s, _a| {
            let headers = HeadersData::from_pairs(std::iter::empty(), true);
            construct(s, None, Origin::Error, 0, String::new(), headers, None)
        });
        def.static_method("redirect", 1, |s, a| {
            a.require(1, "Response.redirect")?;
            let target = crate::util::dom_string(a.get(0))?;
            let url = resolve(s, &target)?;
            let status = if a.get(1).is_undefined() { 302 } else { crate::util::to_u32(a.get(1))? as u16 };
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Err(JsError::Range(format!("Invalid redirect status {status}").into()));
            }
            let headers = HeadersData::from_pairs([("location".to_owned(), url)], true);
            construct(s, None, Origin::Script, status, String::new(), headers, None)
        });
        def.static_method("json", 1, |s, a| {
            let json = a.get(0).to_json(0)?.ok_or_else(|| JsError::Type("Value is not JSON serializable".into()))?;
            let (status, status_text, headers) = parse_init(s, a.get(1))?;
            if is_null_body_status(status) {
                return Err(JsError::Type(format!("Response with null body status {status} cannot have a body").into()));
            }
            if !headers.contains("content-type") {
                headers.append_raw("content-type", "application/json");
            }
            construct(s, None, Origin::Script, status, status_text, headers, Some(Bytes::from(json)))
        });
        def.getter("url", |s, d| Ok(s.string(url_of(d))));
        def.getter("status", |s, d| Ok(s.number(f64::from(status_of(d)))));
        def.getter("statusText", |s, d| Ok(s.string(status_text_of(d))));
        def.getter("ok", |s, d| Ok(s.boolean((200..300).contains(&status_of(d)))));
        def.getter("redirected", |s, d| Ok(s.boolean(redirected_of(d))));
        def.getter("type", |s, d| Ok(s.string(type_of(d))));
        def.getter("body", |s, d| body_stream(s, d));
        def.getter("headers", |s, d| ensure_headers(s, d));
        def.getter("bodyUsed", |s, d| Ok(s.boolean(d.used.get() || stream_state(s, d)?.1)));
        def.promise_method("text", 0, |s, d, _| consume(s, d, ReadKind::Text));
        def.promise_method("json", 0, |s, d, _| consume(s, d, ReadKind::Json));
        def.promise_method("arrayBuffer", 0, |s, d, _| consume(s, d, ReadKind::ArrayBuffer));
        def.promise_method("bytes", 0, |s, d, _| consume(s, d, ReadKind::Bytes));
        def.promise_method("blob", 0, |s, d, _| consume(s, d, ReadKind::Blob));
        def.promise_method("formData", 0, |s, d, _| consume(s, d, ReadKind::FormData));
        def.method("textStream", 0, |s, d, _| {
            let (locked, disturbed) = stream_state(s, d)?;
            if d.used.get() || locked || disturbed {
                return Err(JsError::Type("Response body has already been consumed".into()));
            }
            let stream = body_stream(s, d)?;
            crate::fetch::text_stream(s, stream)
        });
        def.method("clone", 0, |s, d, _| {
            let (locked, disturbed) = stream_state(s, d)?;
            if d.used.get() || locked || disturbed {
                return Err(JsError::Type("Response body has already been consumed".into()));
            }
            if d.script_stream.get() {
                let page = crate::target::page_of(s)?;
                let clone_chunk = crate::structured_clone::realm_clone(s)?;
                let pair = crate::streams::helper(s, &page, "cloneBody", &[hidden(s, d, STREAM)?, clone_chunk.value()])?;
                let pair = pair.as_object().ok_or_else(|| JsError::Type("tee".into()))?;
                let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
                let owner = realm.scope()?;
                let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
                s.set_hidden(wrapper, STREAM, pair.get_index(0)?)?;
                let pairs = d.script_headers.as_ref().map(HeadersData::pairs).unwrap_or_default();
                let headers = HeadersData::from_pairs(pairs, false);
                let clone = wrap_script(s, None, d.origin, d.head.clone(), d.first_url.clone(), d.body.clone(), headers)?;
                return adopt_stream(s, clone, pair.get_index(1)?).map(|o| o.value());
            }
            if d.origin != Origin::Network {
                // Script responses own mutable headers: the clone copies them.
                let pairs = d.script_headers.as_ref().map(HeadersData::pairs).unwrap_or_default();
                let headers = HeadersData::from_pairs(pairs, d.origin == Origin::Error);
                // Its own copy of the bytes: the two bodies' streams read
                // independently (one native body has one stream cursor).
                let body = if d.body.is_null() {
                    d.body.clone()
                } else {
                    Body::constructed(s, Some(d.body.constructed_bytes()), d.body.mime.borrow().clone())
                };
                return wrap_script(s, None, d.origin, d.head.clone(), d.first_url.clone(), body, headers);
            }
            let signal = hidden(s, d, SIGNAL)?;
            wrap(s, &d.head, d.first_url.as_deref(), d.body.clone(), d.credentials, Some(signal))
        });
    }
}

/// `response.body`: null, or the one stream this Response hands out (made on
/// first use over the native body).
fn body_stream<'s>(s: &Scope<'s>, d: &ResponseData) -> JsResult<Value<'s>> {
    hide_opaque_body(d);
    if d.body.is_null() {
        return Ok(s.null());
    }
    let existing = hidden(s, d, STREAM)?;
    if !existing.is_undefined() {
        return Ok(existing);
    }
    let page = crate::target::page_of(s)?;
    let source = s.wrap::<BodySource>(
        StreamData::new(d.body.clone(), d.used.clone()),
        None,
    )?;
    d.source_made.set(true);
    let read = source.get_atom("read")?;
    let cancel = source.get_atom("cancel")?;
    let set_error = source.get_atom("setError")?;
    let stream = crate::streams::helper(s, &page, "fromBody", &[source.value(), read, cancel, set_error])?;
    if d.used.get() {
        // text()/json()/... already read the body: its stream is unusable.
        crate::streams::helper(s, &page, "markConsumed", &[stream])?;
    }
    let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
    s.set_hidden(wrapper, STREAM, stream)?;
    Ok(stream)
}

fn status_of(d: &ResponseData) -> u16 {
    if d.origin == Origin::Error || (d.origin == Origin::Network && opaque(d.head.kind)) {
        0
    } else {
        d.head.status.as_u16()
    }
}

// What script sees of a Response, from its native state. The getters above and everything native
// that takes a Response (the cache, `respondWith`) read these, never a JS property of the object.
fn url_of(d: &ResponseData) -> &str {
    // An opaque filtered response has an empty URL list; an opaque-redirect one keeps it.
    let empty = d.origin != Origin::Network || d.head.kind == ResponseKind::Opaque;
    if empty { "" } else { d.head.url.as_str() }
}
fn status_text_of(d: &ResponseData) -> &str {
    if d.origin == Origin::Error || opaque(d.head.kind) { "" } else { &d.head.status_text }
}
fn redirected_of(d: &ResponseData) -> bool {
    d.origin == Origin::Network && !opaque(d.head.kind) && d.head.redirected
}
fn type_of(d: &ResponseData) -> &'static str {
    match (d.origin, d.head.kind) {
        (Origin::Script, _) => "default",
        (Origin::Error, _) => "error",
        (Origin::Network, ResponseKind::Basic) => "basic",
        (Origin::Network, ResponseKind::Cors) => "cors",
        (Origin::Network, ResponseKind::Opaque) => "opaque",
        (Origin::Network, ResponseKind::OpaqueRedirect) => "opaqueredirect",
    }
}
/// The response is a filtered opaque (or opaque-redirect) one: no script in any realm reads its
/// body, status, headers or URL.
fn hides_body(d: &ResponseData) -> bool {
    d.origin == Origin::Network && opaque(d.head.kind)
}
/// Makes the body of an opaque response unreadable to script before any read that could hand
/// its bytes to a script-visible value (`text()`, `arrayBuffer()`, `body`, ...): the wire's own
/// flag is set when the head arrives, this keeps it consistent with the response's native type
/// at the one place those reads start.
fn hide_opaque_body(d: &ResponseData) {
    if hides_body(d) {
        d.body.mark_opaque();
    }
}

fn is_null_body_status(status: u16) -> bool {
    matches!(status, 101 | 103 | 204 | 205 | 304)
}

/// `ResponseInit`: status (200..=599, default 200), statusText (reason-phrase
/// characters only), headers. `set-cookie`/`set-cookie2` are dropped (the
/// "response" guard forbids them, as it does later writes: `wrap_script`).
fn parse_init(s: &Scope<'_>, init: Value<'_>) -> JsResult<(u16, String, HeadersData)> {
    if init.is_nullish() {
        return Ok((200, String::new(), HeadersData::from_pairs([], false)));
    }
    let Some(o) = init.as_object() else {
        return Err(JsError::Type("ResponseInit must be an object".into()));
    };
    let status = o.get_atom("status")?;
    let status = if status.is_undefined() { 200 } else { crate::util::to_u32(status)? };
    if !(200..=599).contains(&status) {
        return Err(JsError::Range(format!(
            "Failed to construct 'Response': The status provided ({status}) is outside the range [200, 599]."
        ).into()));
    }
    let text = o.get_atom("statusText")?;
    let status_text = if text.is_undefined() { String::new() } else { crate::headers::byte_string(text)? };
    if status_text.chars().any(|c| c == '\r' || c == '\n' || (c < ' ' && c != '\t') || c == '\u{7f}') {
        return Err(JsError::Type("Failed to construct 'Response': Invalid statusText".into()));
    }
    let headers_init = o.get_atom("headers")?;
    let headers = crate::headers::from_init(s, headers_init)?;
    headers.remove("set-cookie");
    headers.remove("set-cookie2");
    Ok((status as u16, status_text, headers))
}

fn resolve(s: &Scope<'_>, target: &str) -> JsResult<String> {
    let base = crate::target::page_of(s)
        .ok()
        .and_then(|p| p.dom.borrow().document_base_url(p.document()).ok().map(str::to_owned));
    let parsed = match base.as_deref().and_then(|b| pyro_net::Url::parse(b).ok()) {
        Some(b) => b.join(target),
        None => pyro_net::Url::parse(target),
    };
    parsed
        .map(|u| u.to_string())
        .map_err(|_| JsError::Type(format!("Failed to execute 'redirect' on 'Response': Invalid URL '{target}'").into()))
}

fn about_blank_url() -> pyro_net::Url {
    static URL: std::sync::OnceLock<pyro_net::Url> = std::sync::OnceLock::new();
    URL.get_or_init(|| pyro_net::Url::parse("about:blank").expect("static URL")).clone()
}

fn construct<'s>(
    s: &Scope<'s>,
    new_target: Option<pyro_js::Object<'s>>,
    origin: Origin,
    status: u16,
    status_text: String,
    headers: HeadersData,
    bytes: Option<Bytes>,
) -> JsResult<Value<'s>> {
    let mime = headers.get_joined("content-type").unwrap_or_default();
    let head = ResponseHead {
        url: about_blank_url(),
        // Error responses keep 0 via `Origin::Error`; StatusCode needs a valid code.
        status: pyro_net::http::StatusCode::from_u16(status.max(200))
            .map_err(|_| JsError::Range("Invalid status".into()))?,
        status_text,
        headers: Default::default(),
        mime: mime.clone(),
        charset: None,
        multipart_boundary: pyro_net::parse_content_type_boundary(&mime),
        redirected: false,
        from_cache: false,
        from_prefetch_cache: false,
        kind: ResponseKind::Basic,
        remote_addr: None,
        protocol: pyro_net::http::Version::HTTP_11,
        timing: Default::default(),
    };
    let body = crate::fetch::Body::constructed(s, bytes, mime);
    wrap_script(s, new_target, origin, head, None, body, headers)
}

fn wrap_script<'s>(
    s: &Scope<'s>,
    new_target: Option<pyro_js::Object<'s>>,
    origin: Origin,
    head: ResponseHead,
    first_url: Option<String>,
    body: Rc<Body>,
    headers: HeadersData,
) -> JsResult<Value<'s>> {
    let id = IdentityKey(1 << 57, NEXT_RESPONSE.fetch_add(1, Ordering::Relaxed));
    body.add_consumer();
    let headers = if origin == Origin::Script { headers.guard_response() } else { headers };
    let data = ResponseData {
        origin,
        id,
        realm: s.realm().downgrade(),
        body,
        used: Rc::new(Cell::new(false)),
        head,
        credentials: Credentials::SameOrigin,
        script_stream: Cell::new(false),
        source_made: Cell::new(false),
        native_headers: false,
        script_headers: Some(headers),
        first_url,
    };
    let wrapper = match new_target {
        Some(nt) => s.wrap_new::<Response>(data, nt, Some(id))?,
        None => s.wrap::<Response>(data, Some(id))?,
    };
    Ok(wrapper.value())
}

/// The status and headers of an opaque-redirect Response as the network gave them (script sees
/// status 0 and no headers): a `respondWith` of one answers a navigation, which follows the
/// redirect it names. `None` for any other Response.
pub(crate) fn internal_head(s: &Scope<'_>, response: Value<'_>) -> Option<(u16, Vec<(String, String)>)> {
    let data = s.unwrap::<Response>(response)?;
    if data.origin != Origin::Network || data.head.kind != ResponseKind::OpaqueRedirect {
        return None;
    }
    let headers = data
        .head
        .headers
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), String::from_utf8_lossy(value.as_bytes()).into_owned()))
        .collect();
    Some((data.head.status.as_u16(), headers))
}

fn opaque(kind: ResponseKind) -> bool {
    matches!(kind, ResponseKind::Opaque | ResponseKind::OpaqueRedirect)
}
fn hidden<'s>(s: &Scope<'s>, data: &ResponseData, key: &'static str) -> JsResult<Value<'s>> {
    // A method borrowed from another same-VM realm still addresses the original
    // wrapper's traced properties. Do not root the wrapper in its own payload.
    let realm = data.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(data.id).ok_or(JsError::ContextDestroyed)?;
    Ok(s.get_hidden(wrapper, key)?.unwrap_or(s.undefined()))
}
/// Marks a just constructed Response as having the script stream as its body.
fn adopt_stream<'s>(s: &Scope<'s>, response: Value<'s>, stream: Value<'s>) -> JsResult<Object<'s>> {
    let wrapper = response.as_object().expect("wrapper object");
    let data = s.unwrap::<Response>(response).expect("Response wrapper");
    data.script_stream.set(true);
    s.set_hidden(wrapper, STREAM, stream)?;
    Ok(wrapper)
}
/// (locked, disturbed) of the body stream a script has seen, if any.
fn stream_state(s: &Scope<'_>, data: &ResponseData) -> JsResult<(bool, bool)> {
    // A Response of a closed realm has no wrapper to ask; its native reads
    // report that themselves.
    let Ok(stream) = hidden(s, data, STREAM) else { return Ok((false, false)) };
    if stream.is_undefined() {
        return Ok((false, false));
    }
    let page = crate::target::page_of(s)?;
    Ok((
        crate::streams::helper(s, &page, "isLocked", &[stream])?.to_bool(),
        crate::streams::helper(s, &page, "isDisturbed", &[stream])?.to_bool(),
    ))
}
fn consume<'s>(s: &Scope<'s>, data: &ResponseData, kind: ReadKind) -> JsResult<Value<'s>> {
    // Every read here gives script a value; the cache's and `respondWith`'s hand-off does not come
    // through it (`read_for_cache`, `read_opaque_for_relay`).
    hide_opaque_body(data);
    let (locked, disturbed) = stream_state(s, data)?;
    if locked || disturbed {
        let deferred = s.deferred()?;
        let promise = deferred.promise.get(s);
        deferred.reject(s, JsError::Type("Response body has already been consumed".into()).to_value(s))?;
        return Ok(promise);
    }
    let headers = if matches!(kind, ReadKind::Blob | ReadKind::FormData) {
        // As they are now: a Blob's type and FormData's MIME type come from the headers when the
        // method is called (Chrome), not from changes made while the body is read.
        ensure_headers(s, data).ok().and_then(|v| s.unwrap::<Headers>(v).map(|h| HeadersData::from_pairs(h.pairs(), true)))
    } else {
        None
    };
    if data.script_stream.get() {
        let page = crate::target::page_of(s)?;
        let name = match kind {
            ReadKind::FormData | ReadKind::Blob => "package",
            ReadKind::Text => "text",
            ReadKind::Json => "json",
            // A script's stream has no pieces to share: its bytes, in a buffer.
            ReadKind::ArrayBuffer => "arrayBuffer",
            ReadKind::Bytes => "bytes",
        };
        data.used.set(true);
        let package = if name == "package" {
            s.function("packageBody", move |s, _, args| {
                let bytes = crate::encoding::buffer_source_bytes(s, args.get(0))?
                    .ok_or_else(|| JsError::Type("Expected body bytes".into()))?;
                crate::fetch::package_body(s, kind, bytes, headers.as_ref())
            })?
            .value()
        } else {
            s.undefined()
        };
        let args = [hidden(s, data, STREAM)?, s.string(name), package];
        return crate::streams::helper(s, &page, "consume", &args);
    }
    let used = if data.body.is_null() { false } else { data.used.replace(true) };
    data.body.read(s, kind, used, headers)
}
pub(crate) fn wrap<'s>(
    s: &Scope<'s>,
    head: &ResponseHead,
    first_url: Option<&str>,
    body: Rc<Body>,
    credentials: Credentials,
    signal: Option<Value<'s>>,
) -> JsResult<Value<'s>> {
    let id = IdentityKey(1 << 57, NEXT_RESPONSE.fetch_add(1, Ordering::Relaxed));
    body.add_consumer();
    let data = ResponseData {
        origin: Origin::Network,
        id,
        realm: s.realm().downgrade(),
        body,
        used: Rc::new(Cell::new(false)),
        head: head.clone(),
        credentials,
        script_stream: Cell::new(false),
        source_made: Cell::new(false),
        native_headers: true,
        script_headers: None,
        first_url: first_url.map(str::to_owned),
    };
    let wrapper = s.wrap::<Response>(data, Some(id))?;
    if let Some(signal) = signal {
        s.set_hidden(wrapper, SIGNAL, signal)?;
    }
    Ok(wrapper.value())
}

/// Lazily builds and caches the JS `Headers` wrapper for a network `Response`
/// on first access (avoiding `Headers` allocation when only `r.json()`/`r.text()` is used).
fn ensure_headers<'s>(s: &Scope<'s>, d: &ResponseData) -> JsResult<Value<'s>> {
    let existing = hidden(s, d, HEADERS)?;
    if !existing.is_undefined() {
        return Ok(existing);
    }
    let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
    let headers_data = match &d.script_headers {
        Some(h) => h.clone(),
        None => filtered_headers(&d.head, d.credentials),
    };
    let headers = owner.wrap::<Headers>(headers_data, None)?;
    owner.set_hidden(wrapper, HEADERS, headers.value())?;
    Ok(s.rehome(headers.value()))
}

/// What a native consumer is told of a Response's body: its pieces as the network delivered them
/// (`None`: a null body), or why it cannot be had.
pub(crate) type ChunksDone = Box<dyn for<'a> FnOnce(&Scope<'a>, JsResult<Option<Vec<Bytes>>>)>;

/// What `cache.put()` / `add()` keep of a Response, all of it from the Response's native state:
/// type, URL, status, status text, header list, redirected flag, the `Cross-Origin-Resource-Policy`
/// a filtered response hides, and whether its body was used.
pub(crate) struct Snapshot {
    pub kind: &'static str,
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub redirected: bool,
    pub corp: Option<String>,
    pub body_used: bool,
    /// What "Cache.put" looks at: the status and `Vary` of the response as the network gave it, for a
    /// cors response (whose filtered headers hide a `Vary: *`); an opaque response's are the status 0
    /// and no headers it shows, so one with `Vary: *` or a 206 is stored (WPT cache-put, which Chrome
    /// passes: "Cache.put with a VARY:* opaque response should not reject", "... opaque-filtered HTTP
    /// 206 response").
    pub inner_status: u16,
    pub inner_vary_all: bool,
    pub timing_allow_failed: bool,
    pub internal_head: Option<(u16, Vec<(String, String)>)>,
    /// Internal response final URL and pre-redirect request URL for network responses.
    pub source_url: Option<String>,
    pub first_url: Option<String>,
}
impl Snapshot {
    pub(crate) fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// Whether a `Vary` header among `values` names `*`.
fn vary_names_all<'a>(values: impl Iterator<Item = &'a str>) -> bool {
    values.flat_map(|v| v.split(',')).any(|v| v.trim() == "*")
}

/// A genuine Response's [`Snapshot`]; `None` for anything else (a Proxy, a plain object, a value
/// with a forged prototype).
pub(crate) fn snapshot(s: &Scope<'_>, response: Value<'_>) -> Option<Snapshot> {
    let d = s.unwrap::<Response>(response)?;
    // A header list that cannot be read is not an empty one: no Snapshot.
    let headers = ensure_headers(s, &d).ok().and_then(|v| s.unwrap::<Headers>(v).map(|h| h.pairs()))?;
    let (inner_status, inner_vary_all) = if d.origin == Origin::Network && !opaque(d.head.kind) {
        (
            d.head.status.as_u16(),
            vary_names_all(d.head.headers.get_all("vary").iter().filter_map(|v| v.to_str().ok())),
        )
    } else {
        (
            status_of(&d),
            vary_names_all(headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("vary")).map(|(_, v)| v.as_str())),
        )
    };
    Some(Snapshot {
        inner_status,
        inner_vary_all,
        timing_allow_failed: d.head.timing.timing_allow_failed,
        kind: type_of(&d),
        url: url_of(&d).to_owned(),
        status: status_of(&d),
        status_text: status_text_of(&d).to_owned(),
        headers,
        redirected: redirected_of(&d),
        corp: corp_header(response, s),
        body_used: d.used.get() || stream_state(s, &d).map(|(_, disturbed)| disturbed).unwrap_or(false),
        internal_head: internal_head(s, response).or_else(|| {
            (d.origin == Origin::Network && d.head.kind == ResponseKind::Opaque)
                .then(|| (d.head.status.as_u16(), Vec::new()))
        }),
        source_url: (d.origin == Origin::Network).then(|| d.head.url.to_string()),
        first_url: d.first_url.clone(),
    })
}

/// What `respondWith` answers the client with, from the Response's native state.
pub(crate) struct RespondInfo {
    pub kind: ResponseKind,
    pub status: u16,
    pub internal_status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub url: String,
    /// The `Cross-Origin-Resource-Policy`, final URL, and pre-redirect URL a network response arrived with ([`network_source`]).
    pub source: Option<(Option<String>, String, Option<String>)>,
    /// An opaque response whose bytes the worker's fetch kept: only [`read_opaque_for_relay`]
    /// answers with it, never a body script streams.
    pub opaque_with_bytes: bool,
    /// A network response that followed a redirect (its URL list has more than one entry).
    pub redirected: bool,
    /// The header list a navigation judges (X-Frame-Options, CSP, COOP, COEP, sandbox): for a response
    /// that came from the network the internal response's, as the network gave it (Fetch: a filtered
    /// response's checks look at its internal response, and Chrome's answer to a navigation does:
    /// a cors response with `X-Frame-Options: DENY` does not load in a frame), without `Set-Cookie`,
    /// which the worker's own fetch applied already. `None` for a response a script made or a cache
    /// returned (it has no other list than `headers`).
    pub internal_headers: Option<Vec<(String, String)>>,
    /// The MIME type and charset the network decided for the internal response (a response with two
    /// `Content-Type` lines has one of them, not the two joined): what the navigation's document is.
    pub internal_mime: Option<(String, Option<String>)>,
    /// Whether any hop of the network fetch that produced this response failed the
    /// `Timing-Allow-Origin` check (Resource Timing: a redirect chain where an earlier hop lacked
    /// TAO stays tainted even if the final hop carries `Timing-Allow-Origin: *`).
    pub timing_allow_failed: bool,
    /// Whether an opaque response was fetched without credentials (or by a credentialless /
    /// require-corp service worker) so a `COEP: credentialless` or `DIP: isolate-and-credentialless`
    /// client may accept it without a `Cross-Origin-Resource-Policy` header.
    pub credentialless_opaque: bool,
}

/// "ok", "not-response", "error" (a network error) or "used" (its body was used): Service Worker
/// "handle fetch" steps for the value `respondWith` was given.
pub(crate) fn respond_check(s: &Scope<'_>, value: Value<'_>) -> &'static str {
    let Some(d) = s.unwrap::<Response>(value) else { return "not-response" };
    if d.origin == Origin::Error {
        "error"
    } else if d.used.get() || stream_state(s, &d).map(|(_, disturbed)| disturbed).unwrap_or(false) {
        "used"
    } else {
        "ok"
    }
}

/// The head `respondWith` gives the client for a genuine Response; `None` for anything else. An
/// opaque-redirect response's own redirect status and headers stand in for what script sees.
pub(crate) fn respond_info(s: &Scope<'_>, response: Value<'_>) -> Option<RespondInfo> {
    let d = s.unwrap::<Response>(response)?;
    let headers = ensure_headers(s, &d).ok().and_then(|v| s.unwrap::<Headers>(v).map(|h| h.pairs()))?;
    let mut info = RespondInfo {
        kind: d.head.kind,
        status: status_of(&d),
        internal_status: d.head.status.as_u16(),
        status_text: status_text_of(&d).to_owned(),
        headers,
        url: url_of(&d).to_owned(),
        source: network_source(response, s),
        opaque_with_bytes: d.origin == Origin::Network && opaque(d.head.kind) && !d.body.no_bytes(),
        redirected: redirected_of(&d),
        internal_mime: d.native_headers.then(|| (d.head.mime.clone(), d.head.charset.clone())),
        timing_allow_failed: d.head.timing.timing_allow_failed,
        credentialless_opaque: d.credentials == Credentials::Omit
            || crate::target::page_of(s).is_ok_and(|p| p.embedder_policy() != pyro_net::EmbedderPolicy::UnsafeNone),
        internal_headers: d.native_headers.then(|| {
            d.head
                .headers
                .iter()
                .filter(|(name, _)| !matches!(name.as_str(), "set-cookie" | "set-cookie2"))
                .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().iter().map(|b| char::from(*b)).collect()))
                .collect()
        }),
    };
    if let Some((status, headers)) = internal_head(s, response) {
        info.status = status;
        info.headers = headers;
    }
    Some(info)
}

/// Reads `response`'s body for `cache.put` / `add` (`cache_storage`) into native code: `done` gets
/// the pieces the network delivered it in (an ArrayBuffer's for a script's stream), `None` for a
/// null body. Marks the body used, as `arrayBuffer()` does. An opaque response's bytes (a service
/// worker's fetch keeps them) go to `done` and nowhere else: no script-visible value holds them.
pub(crate) fn read_for_cache(s: &Scope<'_>, response: Value<'_>, done: ChunksDone) -> JsResult<()> {
    let data = s.unwrap::<Response>(response).ok_or_else(|| JsError::Type("Illegal invocation".into()))?;
    if data.script_stream.get() {
        // Its own bytes, from its own stream: they go through a script promise.
        let promise = consume(s, &data, ReadKind::ArrayBuffer)?;
        let (ok, failed) = shared_done(done);
        return s.then(
            promise,
            move |s, value| {
                let bytes = crate::encoding::buffer_source_bytes(s, value).ok().flatten().unwrap_or_default();
                ok(s, Ok(Some(vec![Bytes::from(bytes)])));
            },
            move |s, error| failed(s, Err(JsError::thrown(Persistent::new(s, error)))),
        );
    }
    if data.body.no_bytes() {
        done(s, Ok(None));
        return Ok(());
    }
    let (locked, disturbed) = stream_state(s, &data)?;
    if locked || disturbed || data.used.replace(true) {
        done(s, Err(JsError::Type("Response body has already been consumed".into())));
        return Ok(());
    }
    // The wire keeps opaque bytes only for an opaque response: bytes of any other response never
    // come out of an opaque wire, and an opaque response's never go on as another's.
    let opaque_response = hides_body(&data);
    data.body.read_chunks_native(
        s,
        Box::new(move |s, result| match result {
            Ok((_, opaque_wire)) if opaque_wire != opaque_response => {
                done(s, Err(JsError::Type("The response's body does not belong to its type".into())));
            }
            Ok((chunks, _)) => done(s, Ok(Some(chunks))),
            Err(error) => done(s, Err(error)),
        }),
    );
    Ok(())
}

/// The bytes of an opaque response a service worker's fetch made, for `respondWith` to hand on to
/// the page (script sees a null body): `done` gets them natively once the body has arrived.
/// `false` (and `done` unused) for any response that is not an opaque network one.
pub(crate) fn read_opaque_for_relay(s: &Scope<'_>, response: Value<'_>, done: ChunksDone) -> bool {
    let Some(data) = s.unwrap::<Response>(response) else { return false };
    // No retained bytes (a body-less opaque response): the ordinary path answers head and end.
    if data.origin != Origin::Network || !opaque(data.head.kind) || data.body.no_bytes() {
        return false;
    }
    // `read` ends with the release of a consumer; this read is not the Response's own.
    data.body.add_consumer();
    data.body.read_chunks_native(
        s,
        Box::new(move |s, result| match result {
            Ok((chunks, true)) => done(s, Ok(Some(chunks))),
            Ok((_, false)) => done(s, Err(JsError::Type("The response's body does not belong to its type".into()))),
            Err(error) => done(s, Err(error)),
        }),
    );
    true
}

/// `done` for two reactions of which only one runs.
fn shared_done(done: ChunksDone) -> (ChunksDone, ChunksDone) {
    let cell = Rc::new(std::cell::RefCell::new(Some(done)));
    let other = cell.clone();
    let first: ChunksDone = Box::new(move |s, result| {
        let taken = cell.borrow_mut().take();
        if let Some(done) = taken {
            done(s, result);
        }
    });
    let second: ChunksDone = Box::new(move |s, result| {
        let taken = other.borrow_mut().take();
        if let Some(done) = taken {
            done(s, result);
        }
    });
    (first, second)
}

/// The checks WebAssembly's "compile a potential WebAssembly response" makes of `response`
/// before its bytes compile (WebAssembly Web API, for `compileStreaming` and
/// `instantiateStreaming`, named by `method`): a Response, whose `Content-Type` is
/// `application/wasm`, CORS-same-origin and of an ok status, else a TypeError. A promise of its
/// body as an ArrayBuffer, as `arrayBuffer()` gives it (rejected when the body was used).
pub(crate) fn read_for_wasm<'s>(s: &Scope<'s>, response: Value<'_>, method: Value<'_>) -> JsResult<Value<'s>> {
    let method = method.to_string()?;
    let fail = |reason: &str| JsError::Type(format!("Failed to execute '{method}' on 'WebAssembly': {reason}").into());
    let data = s.unwrap::<Response>(response).ok_or_else(|| fail("Argument 0 must be a Response or a promise of one"))?;
    let headers = ensure_headers(s, &data).ok().and_then(|v| s.unwrap::<Headers>(v).map(|h| h.clone()));
    let content_type = headers
        .and_then(|h| h.pairs().into_iter().find(|(name, _)| name == "content-type"))
        .map(|(_, value)| value);
    // The header value with HTTP tabs and spaces trimmed, no parameters allowed.
    let wasm = content_type
        .as_deref()
        .is_some_and(|v| v.trim_matches(|c| c == ' ' || c == '\t').eq_ignore_ascii_case("application/wasm"));
    if !wasm {
        return Err(fail("Incorrect response MIME type. Expected 'application/wasm'."));
    }
    if data.origin == Origin::Network && opaque(data.head.kind) {
        return Err(fail("The response is not CORS-same-origin"));
    }
    if !(200..300).contains(&status_of(&data)) {
        return Err(fail("HTTP status code is not ok"));
    }
    consume(s, &data, ReadKind::ArrayBuffer)
}

/// A response read back from a cache (`cache_storage`): its stored type
/// ("default" for a script's, "error", or a network one's), URL, status,
/// status text, headers (as script saw them) and body, in a new object.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn stored<'s>(
    s: &Scope<'s>,
    corp: Option<&str>,
    kind: &str,
    url: &str,
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    redirected: bool,
    timing_allow_failed: bool,
    body: Option<Vec<Bytes>>,
) -> JsResult<Value<'s>> {
    stored_with_internal_head(s, corp, kind, url, status, status_text, headers, redirected, timing_allow_failed, body, None, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stored_with_internal_head<'s>(
    s: &Scope<'s>,
    corp: Option<&str>,
    kind: &str,
    url: &str,
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    redirected: bool,
    timing_allow_failed: bool,
    body: Option<Vec<Bytes>>,
    internal_head: Option<&(u16, Vec<(String, String)>)>,
    first_url: Option<&str>,
) -> JsResult<Value<'s>> {
    let (origin, kind) = match kind {
        "default" => (Origin::Script, ResponseKind::Basic),
        "error" => (Origin::Error, ResponseKind::Basic),
        "cors" => (Origin::Network, ResponseKind::Cors),
        "opaque" => (Origin::Network, ResponseKind::Opaque),
        "opaqueredirect" => (Origin::Network, ResponseKind::OpaqueRedirect),
        _ => (Origin::Network, ResponseKind::Basic),
    };
    let mime = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone());
    let (head_status, mut head_headers, head_mime, head_charset) = if let Some((istatus, iheaders)) = internal_head {
        let mut map = pyro_net::http::HeaderMap::new();
        for (name, value) in iheaders {
            if let (Ok(name), Ok(value)) = (
                pyro_net::http::HeaderName::from_bytes(name.as_bytes()),
                pyro_net::http::HeaderValue::from_str(value),
            ) {
                map.append(name, value);
            }
        }
        let (imime, icharset) = map
            .get(pyro_net::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(pyro_net::parse_content_type)
            .unwrap_or_default();
        (*istatus, map, imime, icharset)
    } else {
        (status, Default::default(), mime.clone().unwrap_or_default(), None)
    };
    // A filtered response hides its `Cross-Origin-Resource-Policy` from script, but the cache keeps it
    // for the embedder policy check of a later `match` (and of a `put` of the response again).
    if let Some(corp) = corp.and_then(|c| pyro_net::http::HeaderValue::from_str(c).ok()) {
        head_headers.insert(pyro_net::http::HeaderName::from_static("cross-origin-resource-policy"), corp);
    }
    let multipart_boundary = pyro_net::extract_mime_boundary(&head_headers);
    let head = ResponseHead {
        url: pyro_net::Url::parse(url).unwrap_or_else(|_| pyro_net::Url::parse("about:blank").expect("static URL")),
        // Opaque and error responses read 0 through their kind and origin.
        status: pyro_net::http::StatusCode::from_u16(head_status).unwrap_or(pyro_net::http::StatusCode::OK),
        status_text,
        headers: head_headers,
        mime: head_mime,
        charset: head_charset,
        multipart_boundary,
        redirected,
        from_cache: false,
        from_prefetch_cache: false,
        kind,
        remote_addr: None,
        protocol: pyro_net::http::Version::HTTP_11,
        timing: pyro_net::NetTiming { timing_allow_failed, ..Default::default() },
    };
    let body = crate::fetch::Body::constructed_chunks(s, body, mime.unwrap_or_default());
    if origin == Origin::Network && opaque(kind) {
        body.mark_opaque();
    }
    let headers = HeadersData::from_pairs(headers, origin != Origin::Script);
    wrap_script(s, None, origin, head, first_url.map(str::to_owned), body, headers)
}

/// The `Cross-Origin-Resource-Policy` header `response` arrived with, which a filtered (opaque)
/// response hides from script: its value when it came once, else none (a repeated header is no
/// valid policy). For `cache.put`, which keeps it.
pub(crate) fn corp_header(response: Value<'_>, s: &Scope<'_>) -> Option<String> {
    let data = s.unwrap::<Response>(response)?;
    let mut values = data.head.headers.get_all("cross-origin-resource-policy").iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok().map(str::to_owned),
        _ => None,
    }
}

/// Where a response that came from the network really came from, and the
/// `Cross-Origin-Resource-Policy` it carried (see [`corp_header`]): an opaque response hides both
/// from script. `None` for a response a script made.
pub(crate) fn network_source(response: Value<'_>, s: &Scope<'_>) -> Option<(Option<String>, String, Option<String>)> {
    let data = s.unwrap::<Response>(response)?;
    (data.origin == Origin::Network).then(|| (corp_header(response, s), data.head.url.to_string(), data.first_url.clone()))
}

pub(crate) fn filtered_headers(head: &ResponseHead, credentials: Credentials) -> HeadersData {
    let exposed = pyro_net::cors::exposed_response_headers(&head.headers, credentials);
    let pairs = head
        .headers
        .iter()
        .filter(|(name, _)| {
            let name = name.as_str();
            if opaque(head.kind) || matches!(name, "set-cookie" | "set-cookie2") {
                return false;
            }
            head.kind != ResponseKind::Cors || exposed.iter().any(|n| n == name)
        })
        .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().iter().map(|b| char::from(*b)).collect()));
    HeadersData::from_pairs(pairs, true)
}

/// The native side of `response.body`: streams.js wraps it in a byte
/// ReadableStream, pulling on each read. Never exposed to pages. The body
/// counts as used from the first read or cancel on.
pub struct StreamData {
    body: Rc<Body>,
    used: Rc<Cell<bool>>,
    /// The stream owns the body consumer from the first read on.
    opened: Cell<bool>,
    /// This stream's position in the body (a clone's stream has its own).
    state: Rc<crate::fetch::StreamState>,
}
impl StreamData {
    pub(crate) fn new(body: Rc<Body>, used: Rc<Cell<bool>>) -> StreamData {
        StreamData { body, used, opened: Cell::new(false), state: Rc::default() }
    }
    /// False when `text()` and the like already took the body.
    fn open(&self) -> bool {
        if self.opened.get() {
            return true;
        }
        if self.used.get() {
            return false;
        }
        self.opened.set(true);
        self.used.set(true);
        self.body.open_stream(&self.state);
        true
    }
}
impl Drop for StreamData {
    fn drop(&mut self) {
        // Never read nor consumed: nothing else releases the consumer.
        if !self.used.get() {
            self.body.release_consumer();
        }
    }
}
pub struct BodySource;
impl JsClass for BodySource {
    const NAME: &'static str = "ResponseBodySource";
    type Data = StreamData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.not_exposed();
        def.method("read", 0, |s, d, _a| {
            d.open();
            d.body.stream_read(s, &d.state)
        });
        def.method("cancel", 0, |s, d, _a| {
            if d.open() {
                d.body.cancel_consumer_stream(&d.state);
            }
            let deferred = s.deferred()?;
            deferred.resolve(s, s.undefined())?;
            Ok(deferred.promise.get(s))
        });
        def.method("setError", 1, |s, d, a| {
            d.state.set_error_cb(s, a.get(0));
            Ok(s.undefined())
        });
    }
}
