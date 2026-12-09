//! WebTransport (https://w3c.github.io/webtransport/) in windows and workers.
//!
//! The interfaces are made in JS (webtransport.js) on a realm's first use, over the realm's own ReadableStream and
//! WritableStream, like WebSocketStream. The session itself is pyro-net's ([`pyro_net::NetClient::webtransport`]:
//! HTTP/3 over QUIC on the context's I/O thread); its events come back as tasks posted to the owner's event loop,
//! so nothing polls and a realm without sessions has nothing on its paths.
//!
//! Every decision that is a trust decision is made here, in Rust, and never in the script that page code could
//! have patched the intrinsics under: the URL and its scheme, the secure context, Content-Security-Policy
//! `connect-src` and the Connection-Allowlist (`crate::csp::check_request`), the request headers the page may set
//! (Fetch's forbidden request-header names and the reserved `wt-available-protocols`), the certificate hashes, and
//! the `Origin` of the CONNECT request. Cookies are never read or sent, and the server's `Set-Cookie` is dropped
//! with the other forbidden response headers before script sees the response headers.
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pyro_js::{ClassDef, JsClass, JsError, JsResult, Object, Persistent, RealmId, Scope, Value, WeakRealm};
use pyro_net::{Destination, Request, WebTransportHandle, WebTransportRequest, WtEvent};
use rustc_hash::FxHashMap;

use crate::page::PageDom;
use crate::target::page_of;
use crate::window::WindowHost;

/// Kept on the window or worker realm's native navigator.
const KEY: &str = "lpWebTransport";

/// The interface names of this module; each is an accessor on the global until its first read.
const NAMES: [&str; 9] = [
    "WebTransport",
    "WebTransportError",
    "WebTransportBidirectionalStream",
    "WebTransportDatagramDuplexStream",
    "WebTransportSendStream",
    "WebTransportReceiveStream",
    "WebTransportSendGroup",
    "WebTransportDatagramsWritable",
    "WebTransportWriter",
];

macro_rules! lazy_globals {
    ($def:ident) => {
        $def.global_value_accessor("WebTransport", |s, _| global(s, "WebTransport"), |s, _, value| replace(s, "WebTransport", value));
        $def.global_value_accessor("WebTransportError", |s, _| global(s, "WebTransportError"), |s, _, value| replace(s, "WebTransportError", value));
        $def.global_value_accessor(
            "WebTransportBidirectionalStream",
            |s, _| global(s, "WebTransportBidirectionalStream"),
            |s, _, value| replace(s, "WebTransportBidirectionalStream", value),
        );
        $def.global_value_accessor(
            "WebTransportDatagramDuplexStream",
            |s, _| global(s, "WebTransportDatagramDuplexStream"),
            |s, _, value| replace(s, "WebTransportDatagramDuplexStream", value),
        );
        $def.global_value_accessor(
            "WebTransportSendStream",
            |s, _| global(s, "WebTransportSendStream"),
            |s, _, value| replace(s, "WebTransportSendStream", value),
        );
        $def.global_value_accessor(
            "WebTransportReceiveStream",
            |s, _| global(s, "WebTransportReceiveStream"),
            |s, _, value| replace(s, "WebTransportReceiveStream", value),
        );
        $def.global_value_accessor(
            "WebTransportSendGroup",
            |s, _| global(s, "WebTransportSendGroup"),
            |s, _, value| replace(s, "WebTransportSendGroup", value),
        );
        $def.global_value_accessor(
            "WebTransportDatagramsWritable",
            |s, _| global(s, "WebTransportDatagramsWritable"),
            |s, _, value| replace(s, "WebTransportDatagramsWritable", value),
        );
        $def.global_value_accessor(
            "WebTransportWriter",
            |s, _| global(s, "WebTransportWriter"),
            |s, _, value| replace(s, "WebTransportWriter", value),
        );
    };
}

/// Adds the lazy interface names to pyro-browser's `Window` class.
pub(crate) fn define_globals<W>(def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
    lazy_globals!(def);
}

/// Adds them to a worker's global scope class.
pub(crate) fn define_worker_globals<W: JsClass>(def: &mut ClassDef<W>) {
    lazy_globals!(def);
}

/// `[SecureContext]`: the interfaces exist in a secure context only (an insecure global reads `undefined`).
fn global<'s>(s: &Scope<'s>, name: &str) -> JsResult<Value<'s>> {
    debug_assert!(NAMES.contains(&name));
    let page = page_of(s)?;
    if !crate::secure_context::secure(s, &page) {
        return Ok(s.undefined());
    }
    let value = module(s)?.get(name)?;
    replace(s, name, value)?;
    Ok(value)
}

/// Shadows the accessor with the interface object's usual data property; also what assigning the name does.
fn replace(s: &Scope<'_>, name: &str, value: Value<'_>) -> JsResult<()> {
    let page = page_of(s)?;
    // A window's `Object.defineProperty`, captured before page script ran.
    let define = page.define_properties.borrow().get(&s.realm_id()).map(|p| p.get(s));
    let target = [s.global().value(), s.string(name), value];
    match define.and_then(|v| v.as_object()) {
        Some(define) => {
            let desc = s.object();
            desc.set_atom("value", value)?;
            desc.set_atom("writable", s.boolean(true))?;
            desc.set_atom("enumerable", s.boolean(false))?;
            desc.set_atom("configurable", s.boolean(true))?;
            define.call(None, &[target[0], target[1], desc.value()])?;
        }
        // A worker: the module's, captured when it was made.
        None => {
            module(s)?.get_atom("define")?.as_object().ok_or_else(unavailable)?.call(None, &target)?;
        }
    }
    Ok(())
}

fn unavailable() -> JsError {
    JsError::Type("WebTransport is unavailable".into())
}

/// The realm's module when it was made.
fn existing<'s>(s: &Scope<'s>) -> JsResult<Option<Object<'s>>> {
    let holder = crate::worker_scope::module_holder(s, &page_of(s)?)?;
    Ok(s.get_hidden(holder, KEY)?.and_then(|v| v.as_object()))
}

/// This realm's module, made on first use.
fn module<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    if let Some(module) = existing(s)? {
        return Ok(module);
    }
    let make = s.eval(include_str!("webtransport.js"), Some("pyro://internal/webtransport.js"), 1)?;
    let module = make.as_object().ok_or_else(unavailable)?.call(None, &[natives(s)?.value()])?;
    let holder = crate::worker_scope::module_holder(s, &page_of(s)?)?;
    s.set_hidden(holder, KEY, module)?;
    module.as_object().ok_or_else(unavailable)
}

/// One session, owned by its realm's thread.
struct Session {
    realm: WeakRealm,
    realm_id: RealmId,
    page: Weak<PageDom>,
    /// The WebTransport object, kept alive until the session ends.
    object: Persistent,
    handle: RefCell<Option<WebTransportHandle>>,
    closing: Cell<bool>,
}

thread_local! {
    /// The thread's open sessions by key. Empty unless script opened one.
    static SESSIONS: RefCell<FxHashMap<u64, Rc<Session>>> = RefCell::new(FxHashMap::default());
    static NEXT: Cell<u64> = const { Cell::new(1) };
}

fn session(key: u64) -> Option<Rc<Session>> {
    SESSIONS.with(|sessions| sessions.borrow().get(&key).cloned())
}

/// Runs `f` on the session's handle, if the session is still there.
fn with_handle<R>(key: u64, f: impl FnOnce(&WebTransportHandle) -> R) -> Option<R> {
    let session = session(key)?;
    let handle = session.handle.borrow();
    handle.as_ref().map(f)
}

fn syntax_error(message: impl Into<String>) -> JsError {
    JsError::dom("SyntaxError", format!("Failed to construct 'WebTransport': {}", message.into()))
}

/// The URL steps of `new WebTransport(url)`: an absolute `https:` URL without a fragment. Chrome (and its WPT
/// expectations, `constructor.https.sub.any.js`) parse it without a base, so a relative reference is a SyntaxError.
fn parse_url(input: &str) -> JsResult<pyro_net::Url> {
    let url = pyro_net::Url::parse(input).map_err(|_| syntax_error(format!("The URL '{input}' is invalid.")))?;
    if url.scheme() != "https" {
        return Err(syntax_error(format!("The URL's scheme must be 'https'. '{}' is not allowed.", url.scheme())));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(syntax_error(format!("The URL '{input}' has no host.")));
    }
    if url.fragment().is_some() {
        return Err(syntax_error("The URL contains a fragment identifier. Fragment identifiers are not allowed in WebTransport URLs."));
    }
    Ok(url)
}

/// The `protocols` option: each a non-empty string of at most 512 bytes, no duplicates, and (RFC 8941 String
/// items) printable ASCII only, since the list is sent as a Structured Field.
fn validate_protocols(protocols: &[String]) -> JsResult<()> {
    for (i, protocol) in protocols.iter().enumerate() {
        if protocol.is_empty() || protocol.len() > 512 {
            return Err(syntax_error(format!("The subprotocol '{protocol}' must be 1 to 512 bytes long.")));
        }
        if !protocol.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return Err(syntax_error("A subprotocol contains a character that cannot be sent."));
        }
        if protocols[..i].contains(protocol) {
            return Err(syntax_error(format!("The subprotocol '{protocol}' is duplicated.")));
        }
    }
    Ok(())
}

/// Posts `event` for session `key` to the owner's loop. Runs on the I/O thread.
fn sink(key: u64, poster: crate::page::RemotePoster) -> pyro_net::WtSink {
    Box::new(move |event| poster(Box::new(move || deliver(key, event))))
}

/// Calls the module's `deliver(transport, kind, ...)` in the session's realm.
fn call_deliver(session: &Session, kind: &str, args: impl for<'s> FnOnce(&Scope<'s>) -> JsResult<[Value<'s>; 4]>) {
    let Some(page) = session.page.upgrade() else { return };
    if page.is_disposed() {
        return;
    }
    let Some(realm) = session.realm.upgrade() else { return };
    let Ok(s) = realm.scope() else { return };
    let run = || -> JsResult<()> {
        let module = existing(&s)?.ok_or_else(unavailable)?;
        let deliver = module.get_atom("deliver")?.as_object().ok_or_else(unavailable)?;
        let [a, b, c, d] = args(&s)?;
        deliver.call(None, &[session.object.get(&s), s.string(kind), a, b, c, d])?;
        Ok(())
    };
    if let Err(error) = run() {
        s.report_exception(&error);
    }
}

fn code_value<'s>(s: &Scope<'s>, code: Option<u32>) -> Value<'s> {
    code.map_or_else(|| s.null(), |c| s.number(f64::from(c)))
}

fn deliver(key: u64, event: WtEvent) {
    let Some(session) = session(key) else { return };
    match event {
        WtEvent::Ready { protocol, headers } => call_deliver(&session, "ready", |s| {
            // Immutable (guard "immutable"): the server's response headers, without what Fetch forbids.
            let list = crate::headers::HeadersData::from_pairs(headers, true);
            let headers = s.wrap::<crate::headers::Headers>(list, None)?;
            Ok([s.string(&protocol), headers.value(), s.undefined(), s.undefined()])
        }),
        WtEvent::Failed(_detail) => {
            SESSIONS.with(|sessions| sessions.borrow_mut().remove(&key));
            session.handle.borrow_mut().take();
            // One message for every way a session fails, as Chrome gives: the transport's own text (a TLS alert, a
            // failed lookup, a refused port) would tell a page what a host it must not see is running.
            call_deliver(&session, "failed", |s| Ok([s.string("Opening handshake failed."), s.undefined(), s.undefined(), s.undefined()]));
        }
        WtEvent::Incoming { id, bidi } => {
            call_deliver(&session, "incoming", |s| Ok([s.number(id as f64), s.boolean(bidi), s.undefined(), s.undefined()]))
        }
        WtEvent::Opened { id } => call_deliver(&session, "opened", |s| Ok([s.number(id as f64), s.undefined(), s.undefined(), s.undefined()])),
        WtEvent::OpenFailed { id } => {
            call_deliver(&session, "openFailed", |s| Ok([s.number(id as f64), s.undefined(), s.undefined(), s.undefined()]))
        }
        WtEvent::Data { id, bytes } => call_deliver(&session, "data", |s| {
            Ok([s.number(id as f64), crate::encoding::uint8_array(s, &bytes)?, s.undefined(), s.undefined()])
        }),
        WtEvent::Fin { id } => call_deliver(&session, "fin", |s| Ok([s.number(id as f64), s.undefined(), s.undefined(), s.undefined()])),
        WtEvent::RecvReset { id, code } => {
            call_deliver(&session, "recvReset", |s| Ok([s.number(id as f64), code_value(s, code), s.undefined(), s.undefined()]))
        }
        WtEvent::Sent { id, n } => {
            call_deliver(&session, "sent", |s| Ok([s.number(id as f64), s.number(n as f64), s.undefined(), s.undefined()]))
        }
        WtEvent::Finished { id } => call_deliver(&session, "finished", |s| Ok([s.number(id as f64), s.undefined(), s.undefined(), s.undefined()])),
        WtEvent::SendStopped { id, code } => {
            call_deliver(&session, "sendStopped", |s| Ok([s.number(id as f64), code_value(s, code), s.undefined(), s.undefined()]))
        }
        // The in-flight place of the datagram is given back when this arm ends.
        WtEvent::Datagram(bytes, _place) => {
            call_deliver(&session, "datagram", |s| Ok([crate::encoding::uint8_array(s, &bytes)?, s.undefined(), s.undefined(), s.undefined()]))
        }
        WtEvent::Drain => call_deliver(&session, "drain", |s| Ok([s.undefined(), s.undefined(), s.undefined(), s.undefined()])),
        WtEvent::Closed { clean, code, reason } => {
            SESSIONS.with(|sessions| sessions.borrow_mut().remove(&key));
            session.handle.borrow_mut().take();
            call_deliver(&session, "closed", |s| {
                Ok([s.boolean(clean), s.number(f64::from(code)), s.string(&reason), s.undefined()])
            });
        }
    }
}

/// A session that never reaches the network (blocked by policy, no network client): it fails as one whose
/// connection could not be established.
fn fail_soon(page: &PageDom, key: u64, message: &str) {
    let failed = WtEvent::Failed(message.to_owned());
    match page.remote_poster() {
        Some(poster) => poster(Box::new(move || deliver(key, failed))),
        None => {
            SESSIONS.with(|sessions| sessions.borrow_mut().remove(&key));
        }
    }
}

/// Reads a JS array of strings.
fn strings(list: Object<'_>) -> JsResult<Vec<String>> {
    let len = list.get_atom("length")?.to_number()? as u32;
    let mut out = Vec::with_capacity(len.min(1024) as usize);
    for i in 0..len {
        out.push(list.get_index(i)?.to_string()?);
    }
    Ok(out)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let natives = s.object();
    let constructors = s.function("streamConstructors", |s, _, _| {
        let streams = crate::streams::module(s, &page_of(s)?)?;
        Ok(s.array(&[
            streams.get_atom("ReadableStream")?,
            streams.get_atom("WritableStream")?,
            streams.get_atom("WritableStreamDefaultWriter")?,
        ])?
        .value())
    })?;
    natives.set_atom("streamConstructors", constructors.value())?;
    // connect(object, url, options) -> [key, url]. Throws what the constructor throws; a session that cannot be
    // made for policy reasons is returned all the same and fails asynchronously (`ready` and `closed` reject).
    let connect = s.function("connect", |s, _this, a| {
        let page = page_of(s)?;
        if page.is_disposed() {
            return Err(JsError::ContextDestroyed);
        }
        let input = a.get(1).to_string()?;
        let options = a.get(2).as_object().ok_or_else(unavailable)?;
        // The dictionary's members, converted by the interface (booleans, enum, sequences of strings).
        let allow_pooling = options.get_atom("allowPooling")?.to_bool();
        let congestion = options.get_atom("congestionControl")?.to_string()?;
        let protocols = strings(options.get_atom("protocols")?.as_object().ok_or_else(unavailable)?)?;
        let hashes_value = options.get_atom("hashes")?.as_object().ok_or_else(unavailable)?;
        let hash_count = hashes_value.get_atom("length")?.to_number()? as u32;
        let anticipated = |name: &'static str| -> JsResult<Option<u16>> {
            let v = options.get_atom(name)?;
            Ok(if v.is_null() || v.is_undefined() { None } else { Some(v.to_number()? as u16) })
        };
        let (anticipated_bidi, anticipated_uni) = (anticipated("anticipatedBidi")?, anticipated("anticipatedUni")?);
        let url = parse_url(&input)?;
        // Step: pooling cannot be combined with certificate hashes (a pooled connection was verified for others).
        if allow_pooling && hash_count > 0 {
            return Err(JsError::dom("NotSupportedError", "serverCertificateHashes cannot be used with allowPooling."));
        }
        validate_protocols(&protocols)?;
        let _ = congestion; // The one congestion controller is the default; "throughput" and "low-latency" fall back.
        // The headers option: HeadersInit conversion (TypeError), then the reserved name, then Fetch's guard.
        let headers_init = options.get_atom("headers")?;
        let mut headers = Vec::new();
        if !headers_init.is_undefined() {
            for (name, value) in crate::headers::from_init(s, headers_init)?.pairs() {
                if name == "wt-available-protocols" {
                    return Err(JsError::Type("The wt-available-protocols header cannot be set.".into()));
                }
                // "request" guard: a forbidden request header is silently not set.
                if crate::fetch::forbidden_request_header(&name, &value) {
                    continue;
                }
                headers.push((name, value));
            }
        }
        // The hash list: sha-256 (ASCII case-insensitive) values of 32 bytes; other algorithms are ignored.
        let mut certificate_hashes = Vec::new();
        for i in 0..hash_count {
            let entry = hashes_value.get_index(i)?.as_object().ok_or_else(unavailable)?;
            let algorithm = entry.get_atom("algorithm")?.to_string()?;
            if !algorithm.eq_ignore_ascii_case("sha-256") {
                continue;
            }
            if let Some(bytes) = crate::encoding::buffer_source_bytes(s, entry.get_atom("value")?)? {
                if let Ok(hash) = <[u8; 32]>::try_from(bytes.as_slice()) {
                    certificate_hashes.push(hash);
                }
            }
        }
        let key = NEXT.with(|n| n.replace(n.get() + 1));
        let session = Rc::new(Session {
            realm: s.realm().downgrade(),
            realm_id: s.realm_id(),
            page: Rc::downgrade(&page),
            object: Persistent::new(s, a.get(0)),
            handle: RefCell::new(None),
            closing: Cell::new(false),
        });
        SESSIONS.with(|sessions| sessions.borrow_mut().insert(key, session.clone()));
        let url_text = url.as_str().to_owned();
        // The realm's origin, else its document's (as fetch does): the CONNECT's `origin` header.
        let origin = s.realm().origin().unwrap_or_else(|| {
            let document = page.dom.borrow().document_data(page.document()).map(|d| d.url.to_string()).ok();
            document
                .and_then(|u| pyro_net::Url::parse(&u).ok())
                .map_or_else(|| "null".into(), |u| u.origin().ascii_serialization())
        });
        // Only a secure context gets here (the interface is absent otherwise), the URL is https, and a port the
        // Fetch standard blocks is a failed connection.
        let secure = crate::secure_context::secure(s, &page);
        let bad_port = pyro_net::is_bad_port(url.port_or_known_default().unwrap_or(443));
        // CSP `connect-src`, Connection-Allowlist, and Local Network Access: a blocked session fails like one that could not connect.
        let mut csp = pyro_net::csp::CspRequest::new(url.clone(), pyro_net::csp::RequestDest::Empty);
        csp.webtransport_hashes = hash_count > 0;
        let blocked = crate::csp::check_request(&page, csp, None).is_err() || !crate::fetch::lna_allowed(&page, &url);
        let net = page.net.borrow().clone();
        let poster = page.remote_poster();
        match (net, poster) {
            (Some(net), Some(poster)) if secure && !blocked && !bad_port => {
                let mut defaults = Request::get(url.clone(), Destination::WebSocket);
                page.apply_request_defaults(&mut defaults);
                let request = WebTransportRequest {
                    url,
                    origin,
                    protocols,
                    headers,
                    pin_certificates: hash_count > 0,
                    anticipated_bidi,
                    anticipated_uni,
                    certificate_hashes,
                    defaults: defaults.defaults,
                };
                let handle = net.webtransport(request, sink(key, poster));
                *session.handle.borrow_mut() = Some(handle);
            }
            _ => fail_soon(&page, key, if blocked { "blocked by the page's policy" } else { "the connection cannot be made" }),
        }
        Ok(s.array(&[s.number(key as f64), s.string(&url_text)])?.value())
    })?;
    natives.set_atom("connect", connect.value())?;
    // open(key, bidi, id)
    let open = s.function("open", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let (bidi, id) = (a.get(1).to_bool(), a.get(2).to_number()? as u64);
        with_handle(key, |h| if bidi { h.open_bidirectional(id) } else { h.open_unidirectional(id) });
        Ok(s.undefined())
    })?;
    natives.set_atom("open", open.value())?;
    // write(key, id, bytes) -> length: the chunk is copied now.
    let write = s.function("write", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        let bytes = crate::encoding::buffer_source_bytes(s, a.get(2))?.ok_or_else(|| JsError::Type("Expected a BufferSource.".into()))?;
        let n = bytes.len();
        with_handle(key, |h| h.write(id, bytes.into()));
        Ok(s.number(n as f64))
    })?;
    natives.set_atom("write", write.value())?;
    let finish = s.function("finish", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        with_handle(key, |h| h.finish(id));
        Ok(s.undefined())
    })?;
    natives.set_atom("finish", finish.value())?;
    // reset(key, id, code): abort sending; stopReceive(key, id, code): abort receiving.
    let reset = s.function("reset", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        let code = a.get(2).to_number()?.clamp(0.0, f64::from(u32::MAX)) as u32;
        with_handle(key, |h| h.reset_send(id, code));
        Ok(s.undefined())
    })?;
    natives.set_atom("reset", reset.value())?;
    let stop = s.function("stopReceive", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        let code = a.get(2).to_number()?.clamp(0.0, f64::from(u32::MAX)) as u32;
        with_handle(key, |h| h.stop_receive(id, code));
        Ok(s.undefined())
    })?;
    natives.set_atom("stopReceive", stop.value())?;
    // accepted(key, id): script took the peer-opened stream `id` out of the incoming-streams queue.
    let accepted = s.function("accepted", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        with_handle(key, |h| h.accepted(id));
        Ok(s.undefined())
    })?;
    natives.set_atom("accepted", accepted.value())?;
    // pull(key, id, max): the next bytes of a receive stream.
    let pull = s.function("pull", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        let max = a.get(2).to_number()?.clamp(0.0, 16.0 * 1024.0 * 1024.0) as usize;
        with_handle(key, |h| h.pull(id, max));
        Ok(s.undefined())
    })?;
    natives.set_atom("pull", pull.value())?;
    let priority = s.function("priority", |s, _, a| {
        let (key, id) = (a.get(0).to_number()? as u64, a.get(1).to_number()? as u64);
        let order = a.get(2).to_number()?.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
        with_handle(key, |h| h.set_priority(id, order));
        Ok(s.undefined())
    })?;
    natives.set_atom("priority", priority.value())?;
    // sendDatagram(key, bytes) -> 0 sent, 1 too large, 2 no session.
    let datagram = s.function("sendDatagram", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let bytes = crate::encoding::buffer_source_bytes(s, a.get(1))?.ok_or_else(|| JsError::Type("Expected a BufferSource.".into()))?;
        let status = with_handle(key, |h| match h.send_datagram(bytes.into()) {
            Ok(()) => 0.0,
            Err(pyro_net::WebTransportDatagramError::TooLarge) => 1.0,
            Err(pyro_net::WebTransportDatagramError::Closed) => 2.0,
        });
        Ok(s.number(status.unwrap_or(2.0)))
    })?;
    natives.set_atom("sendDatagram", datagram.value())?;
    // maxDatagramSize(key) -> bytes, or -1 while there is no connection.
    let max = s.function("maxDatagramSize", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let size = with_handle(key, |h| h.max_datagram_size()).flatten();
        Ok(s.number(size.map_or(-1.0, |n| n as f64)))
    })?;
    natives.set_atom("maxDatagramSize", max.value())?;
    // stats(key) -> { ... } or undefined.
    let stats = s.function("stats", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let Some(stats) = with_handle(key, |h| h.stats()).flatten() else { return Ok(s.undefined()) };
        let out = s.object();
        out.set_atom("bytesSent", s.number(stats.bytes_sent as f64))?;
        out.set_atom("bytesReceived", s.number(stats.bytes_received as f64))?;
        out.set_atom("packetsSent", s.number(stats.packets_sent as f64))?;
        out.set_atom("packetsLost", s.number(stats.packets_lost as f64))?;
        out.set_atom("smoothedRtt", s.number(stats.smoothed_rtt_ms))?;
        out.set_atom("minRtt", s.number(stats.min_rtt_ms))?;
        out.set_atom("datagramsSent", s.number(stats.datagrams_sent as f64))?;
        out.set_atom("datagramsReceived", s.number(stats.datagrams_received as f64))?;
        out.set_atom("acks", s.number(stats.acks_received as f64))?;
        Ok(out.value())
    })?;
    natives.set_atom("stats", stats.value())?;
    // acks(key) -> the number of ACK frames the peer has sent, or -1 without a connection.
    let acks = s.function("acks", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        Ok(s.number(with_handle(key, |h| h.acks_received()).flatten().map_or(-1.0, |n| n as f64)))
    })?;
    natives.set_atom("acks", acks.value())?;
    // exportKeyingMaterial(key, label, context, length) -> Uint8Array, or undefined when the session has ended.
    let export = s.function("exportKeyingMaterial", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let label = crate::encoding::buffer_source_bytes(s, a.get(1))?.ok_or_else(|| JsError::Type("Expected a BufferSource.".into()))?;
        let context = crate::encoding::buffer_source_bytes(s, a.get(2))?.ok_or_else(|| JsError::Type("Expected a BufferSource.".into()))?;
        let length = a.get(3).to_number()?.clamp(0.0, 4096.0) as usize;
        match with_handle(key, |h| h.export_keying_material(&label, &context, length)).flatten() {
            Some(bytes) => crate::encoding::uint8_array(s, &bytes),
            None => Ok(s.undefined()),
        }
    })?;
    natives.set_atom("exportKeyingMaterial", export.value())?;
    // flush(key): a task of the owner's loop that delivers `flush` to the session (datagram writes finish in a task of
    // their own, not in a microtask: a script that writes datagrams in a loop must not keep the loop from running).
    let flush = s.function("flush", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        if let Some(poster) = session(key).and_then(|owner| owner.page.upgrade()).and_then(|p| p.remote_poster()) {
            poster(Box::new(move || {
                if let Some(owner) = session(key) {
                    call_deliver(&owner, "flush", |s| Ok([s.undefined(), s.undefined(), s.undefined(), s.undefined()]));
                }
            }));
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("flush", flush.value())?;
    // close(key, code, reason): the closing handshake (the reason is already cut to 1024 bytes).
    let close = s.function("close", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let code = a.get(1).to_number()?.clamp(0.0, f64::from(u32::MAX)) as u32;
        let reason = a.get(2).to_string()?;
        if let Some(session) = session(key) {
            session.closing.set(true);
            if let Some(handle) = session.handle.borrow().as_ref() {
                handle.close(code, reason);
            }
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("close", close.value())?;
    // abort(key): the session ends now with nothing sent (close() while connecting, a failed session).
    let abort = s.function("abort", |s, _, a| {
        let key = a.get(0).to_number()? as u64;
        let session = SESSIONS.with(|sessions| sessions.borrow_mut().remove(&key));
        if let Some(session) = session {
            session.handle.borrow_mut().take();
        }
        Ok(s.undefined())
    })?;
    natives.set_atom("abort", abort.value())?;
    // closeReason(text) -> the longest prefix of at most 1024 UTF-8 bytes, cut at a code point.
    let reason = s.function("closeReason", |s, _, a| {
        let text = a.get(0).to_string()?;
        let mut end = text.len().min(1024);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(s.string(&text[..end]))
    })?;
    natives.set_atom("closeReason", reason.value())?;
    Ok(natives)
}

/// Aborts the sessions of `realm` (navigation, world removal): nothing is sent, no event comes back.
pub(crate) fn cancel_realm(realm: RealmId) {
    let ended: Vec<Rc<Session>> = SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        if sessions.is_empty() {
            return Vec::new();
        }
        let keys: Vec<u64> = sessions.iter().filter(|(_, s)| s.realm_id == realm).map(|(k, _)| *k).collect();
        keys.into_iter().filter_map(|k| sessions.remove(&k)).collect()
    });
    for session in ended {
        session.handle.borrow_mut().take();
    }
}

/// Aborts the sessions of `page`'s realms (document teardown): spec 6.7 terminates them without a CLOSE.
pub(crate) fn dispose(page: &PageDom) {
    let ended: Vec<Rc<Session>> = SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        if sessions.is_empty() {
            return Vec::new();
        }
        let keys: Vec<u64> = sessions
            .iter()
            .filter(|(_, s)| s.page.upgrade().is_none_or(|p| std::ptr::eq(&*p, page)))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter().filter_map(|k| sessions.remove(&k)).collect()
    });
    for session in ended {
        session.handle.borrow_mut().take();
    }
}

/// Terminates open sessions of `page` when entering BFCache, rejecting `.closed` with `source: "session"`.
pub(crate) fn close_for_bfcache(page: &PageDom) {
    let ended: Vec<Rc<Session>> = SESSIONS.with(|sessions| {
        let mut sessions = sessions.borrow_mut();
        if sessions.is_empty() {
            return Vec::new();
        }
        let keys: Vec<u64> = sessions
            .iter()
            .filter(|(_, s)| s.page.upgrade().is_some_and(|p| std::ptr::eq(&*p, page)))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter().filter_map(|k| sessions.remove(&k)).collect()
    });
    for session in ended {
        session.handle.borrow_mut().take();
        call_deliver(&session, "closed", |s| {
            Ok([s.boolean(false), s.number(0.0), s.string(""), s.undefined()])
        });
    }
}

/// Open sessions of this thread (diagnostics, tests).
pub fn open_webtransports() -> usize {
    SESSIONS.with(|sessions| sessions.borrow().len())
}

/// This module's part of [`crate::thread_state::reset_thread`]: what of its state still holds something, if any does.
pub(crate) fn thread_leftover() -> Option<&'static str> {
    if SESSIONS.with(|s| !s.borrow().is_empty()) {
        return Some("webtransport::SESSIONS");
    }
    NEXT.set(1);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_must_be_an_absolute_https_url_without_a_fragment() {
        for bad in ["", "null", "no-scheme", "http://a.test/", "quic-transport://a.test/", "https:///", "https://a.test/#x", "https://a.test:999999/"] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
        assert!(parse_url("https://a.test:4433/path?q=1").is_ok());
    }

    #[test]
    fn protocols_are_distinct_printable_strings() {
        assert!(validate_protocols(&["a".into(), "b".into()]).is_ok());
        assert!(validate_protocols(&["".into()]).is_err());
        assert!(validate_protocols(&["test".into(), "test".into()]).is_err());
        assert!(validate_protocols(&["a".repeat(513)]).is_err());
        assert!(validate_protocols(&["a".repeat(512)]).is_ok());
        for bad in ["\r", "\n", "a\rb", "\0", "\u{1}", "\u{7f}", "\u{8aa4}"] {
            assert!(validate_protocols(&[bad.into()]).is_err(), "{bad:?}");
        }
        assert!(validate_protocols(&["a\"b".into(), "a\\b".into()]).is_ok());
    }
}
