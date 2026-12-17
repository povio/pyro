//! Fetch `Request`: script-created requests (`new Request`) with complete
//! in-memory bodies, which `fetch` accepts as its input.
use crate::{
    fetch::{Body, ReadKind},
    headers::{Headers, HeadersData},
    response::{BodySource, StreamData},
};
use bytes::Bytes;
use pyro_js::{ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Scope, Value, WeakRealm};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
const HEADERS: &str = "__lpRequestHeaders";
const SIGNAL: &str = "__lpRequestSignal";
const STREAM: &str = "__lpRequestStream";

pub struct RequestData {
    id: IdentityKey,
    realm: WeakRealm,
    pub(crate) method: String,
    pub(crate) url: String,
    pub(crate) mode: String,
    pub(crate) credentials: String,
    pub(crate) cache: String,
    pub(crate) redirect: String,
    /// "no-referrer", "client" or a URL.
    pub(crate) referrer: String,
    pub(crate) referrer_policy: String,
    pub(crate) integrity: String,
    pub(crate) keepalive: bool,
    pub(crate) is_reload_navigation: bool,
    pub(crate) is_history_navigation: bool,
    /// Set only on a service worker's FetchEvent request; "" otherwise.
    pub(crate) destination: String,
    /// `Some(origin)` when created from an intercepted FetchEvent.request (`None` inside means
    /// an intercepted navigation with no `Origin`); `None` for script-created Requests.
    pub(crate) preserved_origin: Option<Option<String>>,
    pub(crate) preserved_initiator_origin: Option<String>,
    pub(crate) initial_site: pyro_net::referrer::FetchSite,
    pub(crate) origin_tainted: bool,
    /// A `blob:` URL's object, taken when the Request was made (Fetch "parse a URL" takes the URL's
    /// blob URL entry): revoking the URL afterwards does not break a fetch of the Request.
    pub(crate) blob: Option<pyro_net::BlobBody>,
    pub(crate) body: Rc<Body>,
    headers: HeadersData,
    used: Rc<Cell<bool>>,
    /// `body` was read: its source holds this Request's body consumer.
    source_made: Cell<bool>,
    /// The body is a script's ReadableStream (the hidden STREAM), not `body`'s bytes.
    pub(crate) script_stream: Cell<bool>,
}
impl Drop for RequestData {
    fn drop(&mut self) {
        if !self.used.get() && !self.source_made.get() {
            self.body.release_consumer();
        }
    }
}

impl RequestData {
    /// The body bytes for `fetch(request)`, marking the body used; `None`
    /// for no body. Errors when it was already consumed.
    pub(crate) fn take_body(&self) -> JsResult<Option<Bytes>> {
        if self.body.is_null() {
            return Ok(None);
        }
        if self.used.replace(true) {
            return Err(JsError::Type("Request body has already been consumed".into()));
        }
        Ok(Some(self.body.constructed_bytes()))
    }
    pub(crate) fn header_pairs(&self, _s: &Scope<'_>) -> Vec<(String, String)> {
        self.headers.pairs()
    }
    /// The author's spellings of the header names (`HeadersData::spellings`).
    pub(crate) fn header_spellings(&self, _s: &Scope<'_>) -> Vec<(String, String)> {
        self.headers.spellings()
    }
    pub(crate) fn signal<'s>(&self, s: &Scope<'s>) -> Option<Value<'s>> {
        hidden(s, self, SIGNAL).ok().filter(|v| !v.is_undefined() && !v.is_null())
    }
}

const METHODS: &[&str] = &["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"];
/// RequestInit `referrer`: `""` is `no-referrer`; `about:client` or a URL of
/// another origin than the document's is `client`; else the parsed URL.
pub(crate) fn parse_referrer(page: &crate::page::PageDom, referrer: &str) -> Result<String, String> {
    if referrer.is_empty() {
        return Ok("no-referrer".into());
    }
    let dom = page.dom.borrow();
    let base = dom.document_base_url(page.document()).ok().and_then(|b| pyro_net::Url::parse(b).ok());
    let parsed = pyro_net::Url::options()
        .base_url(base.as_ref())
        .parse(referrer)
        .map_err(|_| format!("Invalid referrer '{referrer}'"))?;
    drop(dom);
    Ok(
        if (parsed.scheme() == "about" && parsed.path() == "client")
            || page.origin_key() != parsed.origin().ascii_serialization()
        {
            "client".into()
        } else {
            parsed.to_string()
        },
    )
}

/// A RequestInit `referrerPolicy` must be a ReferrerPolicy enum value.
pub(crate) fn check_referrer_policy(policy: &str) -> Result<(), String> {
    if REFERRER_POLICIES.contains(&policy) {
        Ok(())
    } else {
        Err(format!("The provided value '{policy}' is not a valid enum value of type ReferrerPolicy."))
    }
}

const REFERRER_POLICIES: &[&str] = &[
    "",
    "no-referrer",
    "no-referrer-when-downgrade",
    "same-origin",
    "origin",
    "strict-origin",
    "origin-when-cross-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn option<'s>(s: &Scope<'s>, init: Value<'s>, key: &'static str) -> JsResult<Value<'s>> {
    match init.as_object() {
        Some(o) => o.get_atom(key),
        None if init.is_null() || init.is_undefined() => Ok(s.undefined()),
        _ => Err(JsError::Type("Failed to construct 'Request': init must be an object".into())),
    }
}

fn string_option<'s>(s: &Scope<'s>, init: Value<'s>, key: &'static str) -> JsResult<Option<String>> {
    let v = option(s, init, key)?;
    if v.is_undefined() {
        Ok(None)
    } else {
        crate::util::dom_string(v).map(Some)
    }
}

pub struct Request;
impl JsClass for Request {
    const NAME: &'static str = "Request";
    type Data = RequestData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(1, |s, nt, a| {
            a.require(1, "Request")?;
            let v = construct(s, Some(nt), a.get(0), a.get(1))?;
            Ok(v.as_object().expect("Request wrapper"))
        });
        def.getter("method", |s, d| Ok(s.string(&d.method)));
        def.getter("url", |s, d| Ok(s.string(&d.url)));
        def.getter("headers", |s, d| ensure_headers(s, d));
        def.getter("destination", |s, d| Ok(s.string(&d.destination)));
        def.getter("referrer", |s, d| {
            Ok(s.string(match d.referrer.as_str() {
                "no-referrer" => "",
                "client" => "about:client",
                url => url,
            }))
        });
        def.getter("referrerPolicy", |s, d| Ok(s.string(&d.referrer_policy)));
        def.getter("mode", |s, d| Ok(s.string(&d.mode)));
        def.getter("credentials", |s, d| Ok(s.string(&d.credentials)));
        def.getter("cache", |s, d| Ok(s.string(&d.cache)));
        def.getter("redirect", |s, d| Ok(s.string(&d.redirect)));
        def.getter("integrity", |s, d| Ok(s.string(&d.integrity)));
        def.getter("keepalive", |s, d| Ok(s.boolean(d.keepalive)));
        def.getter("isReloadNavigation", |s, d| Ok(s.boolean(d.is_reload_navigation)));
        def.getter("isHistoryNavigation", |s, d| Ok(s.boolean(d.is_history_navigation)));
        def.getter("signal", |s, d| ensure_signal(s, d));
        def.getter("duplex", |s, _d| Ok(s.string("half")));
        def.getter("body", |s, d| body_stream(s, d));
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
                return Err(JsError::Type("Request body is already used".into()));
            }
            let stream = body_stream(s, d)?;
            crate::fetch::text_stream(s, stream)
        });
        def.method("clone", 0, |s, d, _| {
            let (locked, disturbed) = stream_state(s, d)?;
            if d.used.get() || locked || disturbed {
                return Err(JsError::Type("Request body is already used".into()));
            }
            let bytes = if d.body.is_null() { None } else { Some(d.body.constructed_bytes()) };
            let headers =
                HeadersData::from_pairs(d.header_pairs(s), false).with_spellings(d.header_spellings(s)).guard_request(d.mode == "no-cors");
            let signal = d.signal(s);
            let clone = wrap(s, None, Fields::copy(d), headers, bytes, d.body.mime.borrow().clone(), signal)?;
            if d.script_stream.get() {
                // A script's stream body is teed: this request keeps one branch, the clone the other.
                let page = crate::target::page_of(s)?;
                let clone_chunk = crate::structured_clone::realm_clone(s)?;
                let pair =
                    crate::streams::helper(s, &page, "cloneBody", &[hidden(s, d, STREAM)?, clone_chunk.value()])?;
                let pair = pair.as_object().ok_or_else(|| JsError::Type("tee".into()))?;
                let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
                let owner = realm.scope()?;
                let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
                s.set_hidden(wrapper, STREAM, pair.get_index(0)?)?;
                adopt_stream(s, clone, pair.get_index(1)?)?;
            }
            Ok(clone)
        });
    }
}

/// The non-body fields of a request, as the constructor resolves them.
struct Fields {
    method: String,
    url: String,
    mode: String,
    credentials: String,
    cache: String,
    redirect: String,
    referrer: String,
    referrer_policy: String,
    integrity: String,
    keepalive: bool,
    is_reload_navigation: bool,
    is_history_navigation: bool,
    destination: String,
    preserved_origin: Option<Option<String>>,
    preserved_initiator_origin: Option<String>,
    initial_site: pyro_net::referrer::FetchSite,
    origin_tainted: bool,
    blob: Option<pyro_net::BlobBody>,
}
impl Fields {
    fn copy(d: &RequestData) -> Fields {
        Fields {
            method: d.method.clone(),
            url: d.url.clone(),
            mode: d.mode.clone(),
            credentials: d.credentials.clone(),
            cache: d.cache.clone(),
            redirect: d.redirect.clone(),
            referrer: d.referrer.clone(),
            referrer_policy: d.referrer_policy.clone(),
            integrity: d.integrity.clone(),
            keepalive: d.keepalive,
            is_reload_navigation: d.is_reload_navigation,
            is_history_navigation: d.is_history_navigation,
            destination: d.destination.clone(),
            preserved_origin: d.preserved_origin.clone(),
            preserved_initiator_origin: d.preserved_initiator_origin.clone(),
            initial_site: d.initial_site,
            origin_tainted: d.origin_tainted,
            blob: d.blob.clone(),
        }
    }
}

/// `new Request(input, init)`.
fn construct<'s>(
    s: &Scope<'s>,
    new_target: Option<Object<'s>>,
    input: Value<'s>,
    init: Value<'s>,
) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let input_request = s.unwrap::<Request>(input);
    let has_init = input_request.is_some()
        && init.as_object().is_some_and(|o| {
            [
                "method",
                "headers",
                "body",
                "referrer",
                "referrerPolicy",
                "mode",
                "credentials",
                "cache",
                "redirect",
                "integrity",
                "keepalive",
                "signal",
                "duplex",
                "priority",
                "window",
            ]
            .iter()
            .any(|k| o.get_atom(k).is_ok_and(|v| !v.is_undefined()))
        });
    let (mut fields, mut headers, mut body_bytes, mut body_mime, mut signal) = match &input_request {
        Some(r) => (Fields::copy(r), r.header_pairs(s), None::<Bytes>, r.body.mime.borrow().clone(), r.signal(s)),
        None => {
            let input = crate::util::dom_string(input)?;
            let resolved = crate::html::resolve_url_utf8(&page.dom.borrow(), page.document(), &input);
            let url = pyro_net::Url::parse(&resolved)
                .map_err(|_| JsError::Type(format!("Failed to construct 'Request': Invalid URL '{input}'").into()))?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err(JsError::Type("Failed to construct 'Request': Request cannot be constructed from a URL that includes credentials.".into()));
            }
            // Fetch: a request's URL keeps its fragment (`Request.url` serializes it); fetch()
            // leaves it out of the network request (`fetch::parse_request`) and Cache matching
            // ignores it.
            (
                Fields {
                    method: "GET".into(),
                    url: url.to_string(),
                    mode: "cors".into(),
                    credentials: "same-origin".into(),
                    cache: "default".into(),
                    redirect: "follow".into(),
                    referrer: "client".into(),
                    referrer_policy: String::new(),
                    integrity: String::new(),
                    keepalive: false,
                    is_reload_navigation: false,
                    is_history_navigation: false,
                    destination: String::new(),
                    preserved_origin: None,
                    preserved_initiator_origin: None,
                    initial_site: pyro_net::referrer::FetchSite::None,
                    origin_tainted: false,
                    blob: (url.scheme() == "blob")
                        .then(|| page.blob_url(url.as_str()))
                        .flatten()
                        .map(|(bytes, mime)| pyro_net::BlobBody { bytes, mime }),
                },
                Vec::new(),
                None,
                String::new(),
                None,
            )
        }
    };
    if let Some(priority) = string_option(s, init, "priority")? {
        if !matches!(priority.as_str(), "high" | "low" | "auto") {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': The provided value '{priority}' is not a valid enum value of type RequestPriority."
            ).into()));
        }
    }
    let private_token = option(s, init, "privateToken")?;
    if !private_token.is_undefined() {
        crate::fetch::validate_private_token(s, private_token)?;
    }
    // RequestInit `duplex` is a RequestDuplex enum: "half" is its only value.
    if let Some(duplex) = string_option(s, init, "duplex")?.filter(|d| d != "half") {
        return Err(JsError::Type(format!(
            "Failed to construct 'Request': The provided value '{duplex}' is not a valid enum value of type RequestDuplex."
        ).into()));
    }
    let window_option = option(s, init, "window")?;
    if !window_option.is_undefined() && !window_option.is_null() {
        return Err(JsError::Type("Failed to construct 'Request': 'window' member must be null".into()));
    }
    if has_init {
        if fields.mode == "navigate" {
            fields.mode = "same-origin".into();
        }
        fields.is_reload_navigation = false;
        fields.is_history_navigation = false;
        fields.referrer = "client".into();
        fields.referrer_policy = String::new();
        fields.destination = String::new();
        fields.preserved_origin = None;
        fields.preserved_initiator_origin = None;
        fields.initial_site = pyro_net::referrer::FetchSite::None;
        fields.origin_tainted = false;
    }
    if let Some(referrer) = string_option(s, init, "referrer")? {
        fields.referrer = parse_referrer(&page, &referrer)
            .map_err(|e| JsError::Type(format!("Failed to construct 'Request': {e}").into()))?;
    }
    if let Some(policy) = string_option(s, init, "referrerPolicy")? {
        check_referrer_policy(&policy).map_err(|e| JsError::Type(format!("Failed to construct 'Request': {e}").into()))?;
        fields.referrer_policy = policy;
    }
    if let Some(mode) = string_option(s, init, "mode")? {
        if mode == "navigate" {
            return Err(JsError::Type("Failed to construct 'Request': Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.".into()));
        }
        if !matches!(mode.as_str(), "same-origin" | "no-cors" | "cors") {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': The provided value '{mode}' is not a valid enum value of type RequestMode."
            ).into()));
        }
        fields.mode = mode;
    }
    if let Some(credentials) = string_option(s, init, "credentials")? {
        if !matches!(credentials.as_str(), "omit" | "same-origin" | "include") {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': The provided value '{credentials}' is not a valid enum value of type RequestCredentials."
            ).into()));
        }
        fields.credentials = credentials;
    }
    if let Some(cache) = string_option(s, init, "cache")? {
        if !matches!(cache.as_str(), "default" | "no-store" | "reload" | "no-cache" | "force-cache" | "only-if-cached")
        {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': The provided value '{cache}' is not a valid enum value of type RequestCache."
            ).into()));
        }
        fields.cache = cache;
    }
    if fields.cache == "only-if-cached" && fields.mode != "same-origin" {
        return Err(JsError::Type(
            "Failed to construct 'Request': 'only-if-cached' can be set only with 'same-origin' mode".into(),
        ));
    }
    if let Some(redirect) = string_option(s, init, "redirect")? {
        if !matches!(redirect.as_str(), "follow" | "error" | "manual") {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': The provided value '{redirect}' is not a valid enum value of type RequestRedirect."
            ).into()));
        }
        fields.redirect = redirect;
    }
    if let Some(integrity) = string_option(s, init, "integrity")? {
        fields.integrity = integrity;
    }
    let keepalive = option(s, init, "keepalive")?;
    if !keepalive.is_undefined() {
        fields.keepalive = keepalive.to_bool();
    }
    if let Some(method) = string_option(s, init, "method")? {
        if !is_token(&method) {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': '{method}' is not a valid HTTP method."
            ).into()));
        }
        let upper = method.to_ascii_uppercase();
        if matches!(upper.as_str(), "CONNECT" | "TRACE" | "TRACK") {
            return Err(JsError::Type(format!(
                "Failed to construct 'Request': '{method}' HTTP method is unsupported."
            ).into()));
        }
        fields.method = if METHODS.contains(&upper.as_str()) { upper } else { method };
    }
    if fields.mode == "no-cors" && !matches!(fields.method.as_str(), "GET" | "HEAD" | "POST") {
        return Err(JsError::Type(format!(
            "Failed to construct 'Request': '{}' is unsupported in no-cors mode.",
            fields.method
        ).into()));
    }
    let signal_option = option(s, init, "signal")?;
    if !signal_option.is_undefined() {
        if signal_option.is_null() {
            signal = None;
        } else {
            if s.unwrap::<crate::abort::AbortSignal>(signal_option).is_none() {
                return Err(JsError::Type(
                    "Failed to construct 'Request': member signal is not of type AbortSignal.".into(),
                ));
            }
            signal = Some(signal_option);
        }
    }
    let headers_option = option(s, init, "headers")?;
    // The author's spellings of the names (Chrome writes them on an HTTP/1 request), those of the input
    // Request unless `init.headers` replaces the list.
    let mut spellings = input_request.as_ref().map_or_else(Vec::new, |r| r.header_spellings(s));
    if !headers_option.is_undefined() {
        let list = crate::headers::from_init(s, headers_option)?;
        headers = list.pairs();
        spellings = list.spellings();
    }
    // The "request" guard runs when constructing a fresh request or when `init` is non-empty
    // (`new Request(event.request)` keeps browser-added headers such as `Range` intact).
    if input_request.is_none() || has_init {
        headers.retain(|(name, value)| !crate::fetch::forbidden_request_header(name, value));
        if fields.mode == "no-cors" {
            headers.retain(|(name, value)| crate::headers::no_cors_safelisted(name, value));
        }
    }
    // A script's ReadableStream that becomes the body (init's, or the input Request's).
    let mut stream_body: Option<Value<'s>> = None;
    let body_option = option(s, init, "body")?;
    if !body_option.is_undefined() && !body_option.is_null() {
        if matches!(fields.method.as_str(), "GET" | "HEAD") {
            return Err(JsError::Type(
                "Failed to construct 'Request': Request with GET/HEAD method cannot have body.".into(),
            ));
        }
        if crate::streams::is_stream(s, body_option)? {
            // A streaming body (Fetch "extract a body" of a ReadableStream): `duplex` must be
            // "half", the stream must be usable, and it sets no Content-Type.
            if option(s, init, "duplex")?.as_string().as_deref() != Some("half") {
                return Err(JsError::Type(
                    "Failed to construct 'Request': The `duplex` member must be specified for a request with a streaming body".into(),
                ));
            }
            let page = crate::target::page_of(s)?;
            if crate::streams::helper(s, &page, "isLocked", &[body_option])?.to_bool()
                || crate::streams::helper(s, &page, "isDisturbed", &[body_option])?.to_bool()
            {
                return Err(JsError::Type(
                    "Failed to construct 'Request': The body stream is locked or disturbed".into(),
                ));
            }
            if fields.keepalive {
                return Err(JsError::Type(
                    "Failed to construct 'Request': keepalive cannot be set for a request with a streaming body".into(),
                ));
            }
            stream_body = Some(body_option);
            body_bytes = Some(Bytes::new());
            body_mime = String::new();
        } else {
            let (bytes, mime) = crate::fetch::extract_body(s, body_option)?;
            if !mime.is_empty() && !headers.iter().any(|(n, _)| n == "content-type") {
                headers.push(("content-type".into(), mime.clone()));
            }
            body_bytes = Some(bytes);
            body_mime = mime;
        }
    } else if let Some(r) = &input_request {
        // The input's body moves to the new request.
        if !r.body.is_null() {
            if matches!(fields.method.as_str(), "GET" | "HEAD") {
                return Err(JsError::Type(
                    "Failed to construct 'Request': Request with GET/HEAD method cannot have body.".into(),
                ));
            }
            // An input whose body stream a reader locked or read cannot lend it.
            let (locked, disturbed) = stream_state(s, r)?;
            if locked || disturbed {
                return Err(JsError::Type(
                    "Failed to construct 'Request': Cannot construct a Request with a Request object that has already been used.".into(),
                ));
            }
            if r.script_stream.get() {
                // Checked before the stream moves, so a refused input keeps its body.
                if fields.mode == "no-cors" {
                    return Err(no_cors_stream());
                }
                // The input's stream moves: the input's body is used from now on.
                if r.used.replace(true) {
                    return Err(JsError::Type("Failed to construct 'Request': Request body is already used".into()));
                }
                stream_body = Some(hidden(s, r, STREAM)?);
                body_bytes = Some(Bytes::new());
            } else {
                body_bytes = Some(r.take_body()?.unwrap_or_default());
            }
        }
    }
    // The body's MIME type is the request's Content-Type header.
    if let Some((_, ct)) = headers.iter().find(|(n, _)| n == "content-type") {
        body_mime = ct.clone();
    }
    if stream_body.is_some() && fields.mode == "no-cors" {
        return Err(no_cors_stream());
    }
    let headers = HeadersData::from_pairs(headers, false).with_spellings(spellings).guard_request(fields.mode == "no-cors");
    let request = wrap(s, new_target, fields, headers, body_bytes, body_mime, signal)?;
    if let Some(stream) = stream_body {
        adopt_stream(s, request, stream)?;
    }
    Ok(request)
}

fn no_cors_stream() -> JsError {
    JsError::Type("Failed to construct 'Request': A no-cors request cannot have a streaming body".into())
}

/// Makes `stream`, a script's ReadableStream, the body of the Request `request`.
fn adopt_stream<'s>(s: &Scope<'s>, request: Value<'s>, stream: Value<'s>) -> JsResult<()> {
    let wrapper = request.as_object().expect("Request wrapper");
    let data = s.unwrap::<Request>(request).expect("Request wrapper");
    data.script_stream.set(true);
    s.set_hidden(wrapper, STREAM, stream)
}

/// WebIDL `RequestInfo` for the cache: a genuine Request as it is, anything else through
/// `new Request(input)`. A Proxy or a plain object with a Request's prototype is not one.
pub(crate) fn request_info<'s>(s: &Scope<'s>, input: Value<'s>, init: Value<'s>) -> JsResult<Value<'s>> {
    if init.is_undefined() && s.unwrap::<Request>(input).is_some() {
        return Ok(input);
    }
    construct(s, None, input, init)
}

/// What the cache compares of a genuine Request, from its native state: URL (fragment included),
/// method, and its header list. `None` for anything that is not a Request.
pub(crate) fn cache_key(s: &Scope<'_>, value: Value<'_>) -> Option<(String, String, Vec<(String, String)>)> {
    let d = s.unwrap::<Request>(value)?;
    Some((d.url.clone(), d.method.clone(), d.header_pairs(s)))
}

pub(crate) fn navigation_flags(s: &Scope<'_>, value: Value<'_>) -> (bool, bool) {
    s.unwrap::<Request>(value).map_or((false, false), |d| (d.is_reload_navigation, d.is_history_navigation))
}

pub(crate) fn credentials_omit(s: &Scope<'_>, value: Value<'_>) -> bool {
    s.unwrap::<Request>(value).is_some_and(|d| d.credentials == "omit")
}

pub(crate) fn from_cache<'s>(
    s: &Scope<'s>,
    url: &str,
    method: &str,
    headers: &[(String, String)],
    is_reload_navigation: bool,
    is_history_navigation: bool,
) -> JsResult<Value<'s>> {
    let mime = headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone());
    let headers = HeadersData::from_pairs(headers.to_vec(), false).guard_request(false);
    let fields = Fields {
        method: method.to_owned(),
        url: url.to_owned(),
        mode: "cors".into(),
        credentials: "same-origin".into(),
        cache: "default".into(),
        redirect: "follow".into(),
        referrer: "client".into(),
        referrer_policy: String::new(),
        integrity: String::new(),
        keepalive: false,
        is_reload_navigation,
        is_history_navigation,
        destination: String::new(),
        preserved_origin: None,
        preserved_initiator_origin: None,
        initial_site: pyro_net::referrer::FetchSite::None,
        origin_tainted: false,
        blob: None,
    };
    wrap(s, None, fields, headers, None, mime.unwrap_or_default(), None)
}

/// The script ReadableStream that is `value`'s body when `value` is a Request made with one.
pub(crate) fn script_body_stream<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Option<Value<'s>>> {
    match s.unwrap::<Request>(value) {
        Some(d) if d.script_stream.get() => Ok(Some(hidden(s, &d, STREAM)?)),
        _ => Ok(None),
    }
}

/// A service worker's view of an intercepted request (FetchEvent `request`):
/// its fields as the client's fetch resolved them, `navigate` mode and a
/// cross-origin referrer included, which `new Request` would refuse.
pub(crate) struct Intercepted {
    pub method: String,
    pub url: String,
    pub mode: &'static str,
    pub credentials: &'static str,
    pub cache: &'static str,
    pub redirect: &'static str,
    pub referrer: String,
    pub referrer_policy: String,
    pub integrity: String,
    pub keepalive: bool,
    pub is_reload_navigation: bool,
    pub is_history_navigation: bool,
    pub destination: &'static str,
    pub origin: Option<String>,
    pub initiator_origin: Option<String>,
    pub initial_site: pyro_net::referrer::FetchSite,
    pub origin_tainted: bool,
    pub headers: Vec<(String, String)>,
    pub body: Option<Bytes>,
}

pub(crate) fn intercepted<'s>(s: &Scope<'s>, r: Intercepted) -> JsResult<Value<'s>> {
    let mime = r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone());
    let headers = HeadersData::from_pairs(r.headers, true).guard_request(r.mode == "no-cors");
    let fields = Fields {
        method: r.method,
        url: r.url,
        mode: r.mode.into(),
        credentials: r.credentials.into(),
        cache: r.cache.into(),
        redirect: r.redirect.into(),
        referrer: r.referrer,
        referrer_policy: r.referrer_policy,
        integrity: r.integrity,
        keepalive: r.keepalive,
        is_reload_navigation: r.is_reload_navigation,
        is_history_navigation: r.is_history_navigation,
        destination: r.destination.into(),
        preserved_origin: Some(r.origin),
        preserved_initiator_origin: r.initiator_origin,
        initial_site: r.initial_site,
        origin_tainted: r.origin_tainted,
        blob: None,
    };
    wrap(s, None, fields, headers, r.body, mime.unwrap_or_default(), None)
}

fn wrap<'s>(
    s: &Scope<'s>,
    new_target: Option<Object<'s>>,
    fields: Fields,
    headers: HeadersData,
    bytes: Option<Bytes>,
    mime: String,
    signal: Option<Value<'s>>,
) -> JsResult<Value<'s>> {
    let id = IdentityKey(1 << 58, NEXT_REQUEST.fetch_add(1, Ordering::Relaxed));
    let body = Body::constructed(s, bytes, mime);
    body.add_consumer();
    let data = RequestData {
        id,
        realm: s.realm().downgrade(),
        method: fields.method,
        url: fields.url,
        mode: fields.mode,
        credentials: fields.credentials,
        cache: fields.cache,
        redirect: fields.redirect,
        referrer: fields.referrer,
        referrer_policy: fields.referrer_policy,
        integrity: fields.integrity,
        keepalive: fields.keepalive,
        is_reload_navigation: fields.is_reload_navigation,
        is_history_navigation: fields.is_history_navigation,
        destination: fields.destination,
        preserved_origin: fields.preserved_origin,
        preserved_initiator_origin: fields.preserved_initiator_origin,
        initial_site: fields.initial_site,
        origin_tainted: fields.origin_tainted,
        blob: fields.blob,
        body,
        headers,
        used: Rc::new(Cell::new(false)),
        source_made: Cell::new(false),
        script_stream: Cell::new(false),
    };
    let wrapper = match new_target {
        Some(nt) => s.wrap_new::<Request>(data, nt, Some(id))?,
        None => s.wrap::<Request>(data, Some(id))?,
    };
    if let Some(v) = signal {
        let sig = crate::abort::new_signal(s)?;
        let list = s.array(&[v])?;
        crate::abort::link_dependents(s, sig, list, 1)?;
        s.set_hidden(wrapper, SIGNAL, sig.value())?;
    }
    Ok(wrapper.value())
}

fn ensure_headers<'s>(s: &Scope<'s>, d: &RequestData) -> JsResult<Value<'s>> {
    let existing = hidden(s, d, HEADERS)?;
    if !existing.is_undefined() {
        return Ok(existing);
    }
    let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
    let headers = owner.wrap::<Headers>(d.headers.clone(), None)?;
    owner.set_hidden(wrapper, HEADERS, headers.value())?;
    Ok(s.rehome(headers.value()))
}

fn ensure_signal<'s>(s: &Scope<'s>, d: &RequestData) -> JsResult<Value<'s>> {
    let existing = hidden(s, d, SIGNAL)?;
    if !existing.is_undefined() {
        return Ok(existing);
    }
    let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
    let sig = crate::abort::new_signal(&owner)?;
    owner.set_hidden(wrapper, SIGNAL, sig.value())?;
    Ok(s.rehome(sig.value()))
}

fn hidden<'s>(s: &Scope<'s>, data: &RequestData, key: &'static str) -> JsResult<Value<'s>> {
    let realm = data.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(data.id).ok_or(JsError::ContextDestroyed)?;
    Ok(s.get_hidden(wrapper, key)?.unwrap_or(s.undefined()))
}

/// `request.body`: null, or the one stream this Request hands out (made on
/// first use over the native body).
fn body_stream<'s>(s: &Scope<'s>, d: &RequestData) -> JsResult<Value<'s>> {
    if d.body.is_null() {
        return Ok(s.null());
    }
    let existing = hidden(s, d, STREAM)?;
    if !existing.is_undefined() {
        return Ok(existing);
    }
    let page = crate::target::page_of(s)?;
    let source = s.wrap::<BodySource>(StreamData::new(d.body.clone(), d.used.clone()), None)?;
    d.source_made.set(true);
    let read = source.get_atom("read")?;
    let cancel = source.get_atom("cancel")?;
    let set_error = source.get_atom("setError")?;
    let stream = crate::streams::helper(s, &page, "fromBody", &[source.value(), read, cancel, set_error])?;
    if d.used.get() {
        // text()/json()/... or fetch() already read the body: its stream is unusable.
        crate::streams::helper(s, &page, "markConsumed", &[stream])?;
    }
    let realm = d.realm.upgrade().ok_or(JsError::ContextDestroyed)?;
    let owner = realm.scope()?;
    let wrapper = owner.lookup_identity(d.id).ok_or(JsError::ContextDestroyed)?;
    s.set_hidden(wrapper, STREAM, stream)?;
    Ok(stream)
}

fn stream_state(s: &Scope<'_>, data: &RequestData) -> JsResult<(bool, bool)> {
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

fn consume<'s>(s: &Scope<'s>, data: &RequestData, kind: ReadKind) -> JsResult<Value<'s>> {
    let (locked, disturbed) = stream_state(s, data)?;
    // A script stream body that moved to another Request is that Request's now.
    if locked || disturbed || (data.script_stream.get() && data.used.get()) {
        let deferred = s.deferred()?;
        let promise = deferred.promise.get(s);
        deferred.reject(s, JsError::Type("Request body has already been consumed".into()).to_value(s))?;
        return Ok(promise);
    }
    let headers = if matches!(kind, ReadKind::Blob | ReadKind::FormData) {
        // As they are now: a Blob's type and FormData's MIME type come from the headers when the
        // method is called (Chrome), not from changes made while the body is read.
        Some(HeadersData::from_pairs(data.headers.pairs(), true))
    } else {
        None
    };
    if data.script_stream.get() {
        // The body is a script's stream: read it to its end (as Response's consume does).
        let page = crate::target::page_of(s)?;
        let name = match kind {
            ReadKind::FormData | ReadKind::Blob => "package",
            ReadKind::Text => "text",
            ReadKind::Json => "json",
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
