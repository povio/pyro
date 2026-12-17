//! `Runtime` domain over pyro-js (upstream delegates this to v8_inspector).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pyro_js::{ConsoleLevel, JsException, Persistent, Realm, RealmId, RootedVec, Scope, Value};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::remote::{self, Described};
use super::{EngineHost, Queued};
use crate::msg::{self, CdpError, CdpResult};
use crate::runtime_protocol::{CallArgument, ExceptionDetails, ExecutionContextId, RemoteObject, RemoteValue};
use crate::target::{PageCommand, PageKey};

pub(crate) fn context_id(realm: RealmId) -> ExecutionContextId {
    i64::from(realm.0)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContextAuxData<'a> {
    is_default: bool,
    #[serde(rename = "type")]
    kind: &'static str,
    frame_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ContextDescription<'a> {
    id: ExecutionContextId,
    origin: &'a str,
    name: &'a str,
    unique_id: String,
    aux_data: ContextAuxData<'a>,
}

/// `Runtime.ExecutionContextDescription` for a realm of `frame_id`.
pub(crate) fn context_description<'a>(
    realm: RealmId,
    world: Option<&'a str>,
    origin: &'a str,
    frame_id: &'a str,
) -> ContextDescription<'a> {
    ContextDescription {
        id: context_id(realm),
        origin: if origin == "null" { "" } else { origin },
        name: world.unwrap_or(""),
        unique_id: realm.0.to_string(),
        aux_data: ContextAuxData {
            is_default: world.is_none(),
            kind: if world.is_none() { "default" } else { "isolated" },
            frame_id,
        },
    }
}

/// Most `awaitPromise` replies that may wait for settlement per connection.
pub(crate) const MAX_PENDING_REPLIES: usize = 10_000;

/// What to do with a value once it is available (now or after a promise settles).
///
/// A reply is answered at most once. Pending replies are registered with the
/// host: detaching their session cancels them silently, and destroying their
/// execution context answers them with an error, as Chrome does. The handle
/// table is held weakly so a closure kept alive by JavaScript cannot keep a
/// detached session's handles.
pub(crate) struct Reply {
    /// Replies go through the engine notification queue, not straight to the
    /// connection, so they stay behind events the evaluation produced.
    collector: Rc<super::Collector>,
    pub(crate) session_id: String,
    id: u64,
    by_value: bool,
    /// `generatePreview`: object results carry a `Runtime.ObjectPreview`.
    preview: bool,
    group: Option<Rc<str>>,
    pub(crate) context: ExecutionContextId,
    handles: Weak<remote::Handles>,
    done: Cell<bool>,
}

/// `{"result": .., "exceptionDetails": ..}` serialized straight into the
/// frame: going through `json!` would copy a by-value result into a tree.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ResultBody<'a> {
    result: &'a RemoteObject,
    #[serde(skip_serializing_if = "Option::is_none")]
    exception_details: Option<&'a ExceptionDetails>,
}

/// Direct JSON frame writer for `{"id":..,"result":{"result":..},"sessionId":..}`
/// on the common no-exception, no-preview `RemoteObject` shapes, avoiding
/// `serde_json::to_writer` overhead. Falls back to `msg::result_frame` for any
/// string needing escaping or uncommon field combinations.
fn fast_remote_result_frame(id: u64, remote: &RemoteObject, session_id: &str) -> crate::ws::OutFrame {
    if remote.preview.is_none()
        && remote.unserializable_value.is_none()
        && msg::is_plain_json_str(session_id)
    {
        if let Some(frame) = try_write_remote_result_frame(id, remote, session_id) {
            return frame;
        }
    }
    msg::result_frame(id, &ResultBody { result: remote, exception_details: None }, Some(session_id))
}

fn try_write_remote_result_frame(id: u64, remote: &RemoteObject, session_id: &str) -> Option<crate::ws::OutFrame> {
    let mut frame = crate::ws::OutFrame::take_pooled(256);
    let buf = frame.payload();
    buf.extend_from_slice(br#"{"id":"#);
    msg::write_u64(buf, id);
    buf.extend_from_slice(br#","result":{"result":{"type":""#);
    buf.extend_from_slice(remote.kind.as_bytes());
    buf.push(b'"');
    if let Some(sub) = remote.subtype {
        buf.extend_from_slice(br#","subtype":""#);
        buf.extend_from_slice(sub.as_bytes());
        buf.push(b'"');
    }
    if let Some(cn) = remote.class_name.as_deref() {
        if !msg::is_plain_json_str(cn) {
            return None;
        }
        buf.extend_from_slice(br#","className":""#);
        buf.extend_from_slice(cn.as_bytes());
        buf.push(b'"');
    }
    if let Some(val) = &remote.value {
        buf.extend_from_slice(br#","value":"#);
        match val {
            RemoteValue::Json(serde_json::Value::Null) => buf.extend_from_slice(b"null"),
            RemoteValue::Json(serde_json::Value::Bool(b)) => {
                buf.extend_from_slice(if *b { b"true" } else { b"false" });
            }
            RemoteValue::Json(serde_json::Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    msg::write_i64(buf, i);
                } else if let Some(u) = n.as_u64() {
                    msg::write_u64(buf, u);
                } else {
                    return None;
                }
            }
            RemoteValue::Json(serde_json::Value::String(s)) => {
                if !msg::is_plain_json_str(s) {
                    return None;
                }
                buf.push(b'"');
                buf.extend_from_slice(s.as_bytes());
                buf.push(b'"');
            }
            RemoteValue::Raw(raw) => {
                buf.extend_from_slice(raw.get().as_bytes());
            }
            RemoteValue::Json(_) => return None,
        }
    }
    if let Some(desc) = remote.description.as_deref() {
        if !msg::is_plain_json_str(desc) {
            return None;
        }
        buf.extend_from_slice(br#","description":""#);
        buf.extend_from_slice(desc.as_bytes());
        buf.push(b'"');
    }
    if let Some(oid) = remote.object_id.as_deref() {
        if !msg::is_plain_json_str(oid) {
            return None;
        }
        buf.extend_from_slice(br#","objectId":""#);
        buf.extend_from_slice(oid.as_bytes());
        buf.push(b'"');
    }
    buf.extend_from_slice(br#"}},"sessionId":""#);
    buf.extend_from_slice(session_id.as_bytes());
    buf.extend_from_slice(br#""}"#);
    Some(frame)
}

impl Reply {
    fn value(&self, scope: &Scope<'_>, value: Value<'_>) {
        if self.done.get() {
            return;
        }
        let Some(handles) = self.handles.upgrade() else { return self.done.set(true) };
        let describe = crate::perf::span("remote.describe");
        let result = remote::describe(scope, value, self.by_value).map(|mut d| {
            if self.preview && d.keep.is_some() {
                remote::add_preview(scope, value, &mut d.remote);
            }
            d
        });
        drop(describe);
        if self.done.get() {
            return; // describe ran JavaScript, which may have cancelled us
        }
        let _t = crate::perf::span("remote.register+reply");
        match result.and_then(|d| remote::register(d, &handles, self.context, self.group.as_deref())) {
            Ok(remote) => {
                if !self.done.replace(true) {
                    self.collector.push(Queued::Frame(fast_remote_result_frame(self.id, &remote, &self.session_id)));
                }
            }
            Err(e) => self.error(&e),
        }
    }

    fn exception(&self, scope: &Scope<'_>, exception: &JsException, exception_id: i64) {
        if self.done.get() {
            return;
        }
        let details = remote::exception_details(scope, exception, exception_id, Some(self.context));
        let result = details.exception.clone().unwrap_or_else(RemoteObject::undefined);
        self.send(&ResultBody { result: &result, exception_details: Some(&details) });
    }

    fn send<T: serde::Serialize>(&self, result: &T) {
        if !self.done.replace(true) {
            self.collector.push(Queued::Frame(msg::result_frame(self.id, result, Some(&self.session_id))));
        }
    }

    pub(crate) fn error(&self, error: &CdpError) {
        if !self.done.replace(true) {
            self.collector.push(Queued::Frame(msg::error_frame(Some(self.id), error, Some(&self.session_id))));
        }
    }

    /// Drops the reply without answering (its session is gone).
    pub(crate) fn cancel(&self) {
        self.done.set(true);
    }

    pub(crate) fn is_done(&self) -> bool {
        self.done.get()
    }

    /// Replies with `value`, or with its settlement when `await_promise` is
    /// set and the value is thenable. The awaited reply runs as a microtask.
    fn settle(
        self,
        host_pending: &PendingReplies,
        scope: &Scope<'_>,
        value: Value<'_>,
        await_promise: bool,
        exception_id: i64,
    ) {
        if !await_promise || !is_thenable(value) {
            self.value(scope, value);
            return;
        }
        let reply = Rc::new(self);
        if let Err(e) = host_pending.register(&reply) {
            reply.error(&e);
            return;
        }
        let (ok, err) = (reply.clone(), reply.clone());
        let then = scope.then(
            value,
            move |s, v| ok.value(s, v),
            move |s, v| {
                let exception = JsException::from_value(s, v);
                err.exception(s, &exception, exception_id);
            },
        );
        if let Err(e) = then {
            reply.error(&remote::js_to_cdp(e));
        }
    }
}

/// Replies waiting for a promise to settle, held strongly.
///
/// The promise reactions hold the reply too, but a never-settling promise
/// nobody references is garbage: once collected (release builds do so before
/// a later navigation), a weakly held reply was gone and `fail_context` had
/// nothing left to answer, so the evaluation never got its reply. A `Reply`
/// owns only the collector queue, strings and a weak handle table, so holding
/// it here creates no cycle; answered or cancelled entries are pruned on every
/// table operation and the table is bounded by `limit`.
pub(crate) struct PendingReplies {
    replies: RefCell<Vec<Rc<Reply>>>,
    limit: Cell<usize>,
}

impl Default for PendingReplies {
    fn default() -> Self {
        PendingReplies { replies: RefCell::new(Vec::new()), limit: Cell::new(MAX_PENDING_REPLIES) }
    }
}

impl PendingReplies {
    fn prune(&self) {
        self.replies.borrow_mut().retain(|r| !r.is_done());
    }

    fn register(&self, reply: &Rc<Reply>) -> CdpResult<()> {
        self.prune();
        let mut replies = self.replies.borrow_mut();
        if replies.len() >= self.limit.get() {
            return Err(CdpError::server("Too many pending awaitPromise evaluations"));
        }
        replies.push(reply.clone());
        Ok(())
    }

    /// The unanswered replies (a snapshot: answering one must not re-enter the table).
    fn live(&self) -> Vec<Rc<Reply>> {
        self.prune();
        self.replies.borrow().clone()
    }

    /// Cancels every pending reply of a detached session.
    pub(crate) fn cancel_session(&self, session_id: &str) {
        for reply in self.live() {
            if reply.session_id == session_id {
                reply.cancel();
            }
        }
        self.prune();
    }

    /// Answers every pending reply of a session with `error` (`Pyro.cancelRun`); how many.
    pub(crate) fn fail_session(&self, session_id: &str, error: &CdpError) -> usize {
        let mut failed = 0;
        for reply in self.live() {
            if reply.session_id == session_id {
                reply.error(error);
                failed += 1;
            }
        }
        self.prune();
        failed
    }

    /// Fails every pending reply whose execution context was destroyed.
    pub(crate) fn fail_context(&self, context: ExecutionContextId) {
        for reply in self.live() {
            if reply.context == context {
                reply.error(&CdpError::server("Execution context was destroyed."));
            }
        }
        self.prune();
    }

    /// Cancels everything (connection teardown).
    pub(crate) fn cancel_all(&self) {
        for reply in self.live() {
            reply.cancel();
        }
        self.prune();
    }

    /// Unanswered replies currently held.
    pub(crate) fn len(&self) -> usize {
        self.prune();
        self.replies.borrow().len()
    }

    pub(crate) fn set_limit(&self, limit: usize) {
        self.limit.set(limit);
    }
}

pub(super) fn is_thenable(value: Value<'_>) -> bool {
    value.as_object().is_some_and(|o| o.get_atom("then").is_ok_and(|t| t.is_function()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvaluateParams<'a> {
    #[serde(borrow)]
    expression: Cow<'a, str>,
    context_id: Option<ExecutionContextId>,
    #[serde(default)]
    return_by_value: bool,
    #[serde(default)]
    await_promise: bool,
    #[serde(borrow)]
    object_group: Option<Cow<'a, str>>,
    #[serde(default)]
    generate_preview: bool,
    /// The evaluation is a user gesture: the document gets sticky
    /// activation (Playwright sets it on every evaluation).
    #[serde(default)]
    user_gesture: bool,
}

fn fast_parse_evaluate(raw: &str) -> Option<EvaluateParams<'_>> {
    let b = raw.as_bytes();
    let mut i = msg::skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = msg::skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return None;
    }
    let mut expression: Option<&str> = None;
    let mut context_id: Option<ExecutionContextId> = None;
    let mut return_by_value = false;
    let mut await_promise = false;
    let mut object_group: Option<&str> = None;
    let mut generate_preview = false;
    let mut user_gesture = false;
    let mut seen: u8 = 0;

    loop {
        let (key, next) = msg::scan_plain_str(raw, i)?;
        i = msg::skip_json_ws(b, next);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = msg::skip_json_ws(b, i + 1);
        match key {
            "expression" => {
                if (seen & 1) != 0 {
                    return None;
                }
                seen |= 1;
                let (v, end) = msg::scan_plain_str(raw, i)?;
                expression = Some(v);
                i = end;
            }
            "contextId" => {
                if (seen & 2) != 0 {
                    return None;
                }
                seen |= 2;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (v, end) = msg::parse_i64_digits(b, i)?;
                    context_id = Some(v);
                    i = end;
                }
            }
            "returnByValue" => {
                if (seen & 4) != 0 {
                    return None;
                }
                seen |= 4;
                let (v, end) = msg::parse_json_bool(b, i)?;
                return_by_value = v;
                i = end;
            }
            "awaitPromise" => {
                if (seen & 8) != 0 {
                    return None;
                }
                seen |= 8;
                let (v, end) = msg::parse_json_bool(b, i)?;
                await_promise = v;
                i = end;
            }
            "objectGroup" => {
                if (seen & 16) != 0 {
                    return None;
                }
                seen |= 16;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (v, end) = msg::scan_plain_str(raw, i)?;
                    object_group = Some(v);
                    i = end;
                }
            }
            "generatePreview" => {
                if (seen & 32) != 0 {
                    return None;
                }
                seen |= 32;
                let (v, end) = msg::parse_json_bool(b, i)?;
                generate_preview = v;
                i = end;
            }
            "userGesture" => {
                if (seen & 64) != 0 {
                    return None;
                }
                seen |= 64;
                let (v, end) = msg::parse_json_bool(b, i)?;
                user_gesture = v;
                i = end;
            }
            _ => {
                i = msg::skip_json_value(b, i, 0)?;
            }
        }
        i = msg::skip_json_ws(b, i);
        match b.get(i) {
            Some(&b',') => i = msg::skip_json_ws(b, i + 1),
            Some(&b'}') => {
                i = msg::skip_json_ws(b, i + 1);
                break;
            }
            _ => return None,
        }
    }
    if i != b.len() {
        return None;
    }
    Some(EvaluateParams {
        expression: Cow::Borrowed(expression?),
        context_id,
        return_by_value,
        await_promise,
        object_group: object_group.map(Cow::Borrowed),
        generate_preview,
        user_gesture,
    })
}

/// CDP `userGesture`: activation of the document of `scope`'s realm.
fn with_user_gesture<R>(scope: &Scope<'_>, enabled: bool, run: impl FnOnce() -> R) -> R {
    if enabled {
        if let Some(page) = scope.embedder::<pyro_webapi::PageDom>() {
            return page.with_debugger_gesture(run);
        }
    }
    run()
}

struct CallFunctionOnParams<'a> {
    /// Raw JSON string literal borrowed from the message: avoids unescaping/allocating
    /// Playwright's ~40 KB declaration on every cache hit.
    function_declaration: &'a str,
    object_id: Option<Cow<'a, str>>,
    execution_context_id: Option<ExecutionContextId>,
    arguments: Vec<CallArgument>,
    return_by_value: bool,
    await_promise: bool,
    object_group: Option<Cow<'a, str>>,
    generate_preview: bool,
    /// The evaluation is a user gesture: the document gets sticky
    /// activation (Playwright sets it on every evaluation).
    user_gesture: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SerdeCallFunctionOnParams<'a> {
    #[serde(borrow)]
    function_declaration: &'a serde_json::value::RawValue,
    #[serde(borrow)]
    object_id: Option<Cow<'a, str>>,
    execution_context_id: Option<ExecutionContextId>,
    #[serde(default)]
    arguments: Vec<CallArgument>,
    #[serde(default)]
    return_by_value: bool,
    #[serde(default)]
    await_promise: bool,
    #[serde(borrow)]
    object_group: Option<Cow<'a, str>>,
    #[serde(default)]
    generate_preview: bool,
    #[serde(default)]
    user_gesture: bool,
}

fn fast_parse_call_function_on(raw: &str) -> Option<CallFunctionOnParams<'_>> {
    let b = raw.as_bytes();
    let mut i = msg::skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = msg::skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return None;
    }
    let mut function_declaration: Option<&str> = None;
    let mut object_id: Option<&str> = None;
    let mut execution_context_id: Option<ExecutionContextId> = None;
    let mut arguments_raw: Option<&str> = None;
    let mut return_by_value = false;
    let mut await_promise = false;
    let mut object_group: Option<&str> = None;
    let mut generate_preview = false;
    let mut user_gesture = false;
    let mut seen: u16 = 0;

    let parse_bool = |b: &[u8], pos: usize| -> Option<(bool, usize)> {
        if b[pos..].starts_with(b"true") {
            Some((true, pos + 4))
        } else if b[pos..].starts_with(b"false") {
            Some((false, pos + 5))
        } else {
            None
        }
    };

    loop {
        let (key, next) = msg::scan_plain_str(raw, i)?;
        i = msg::skip_json_ws(b, next);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = msg::skip_json_ws(b, i + 1);
        match key {
            "functionDeclaration" => {
                if (seen & 1) != 0 {
                    return None;
                }
                seen |= 1;
                let end = msg::skip_json_string(b, i)?;
                function_declaration = Some(&raw[i..end]);
                i = end;
            }
            "objectId" => {
                if (seen & 2) != 0 {
                    return None;
                }
                seen |= 2;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (v, end) = msg::scan_plain_str(raw, i)?;
                    object_id = Some(v);
                    i = end;
                }
            }
            "executionContextId" => {
                if (seen & 4) != 0 {
                    return None;
                }
                seen |= 4;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let start = i;
                    if b.get(i) == Some(&b'-') {
                        i += 1;
                    }
                    let dstart = i;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == dstart || matches!(b.get(i), Some(b'.' | b'e' | b'E')) {
                        return None;
                    }
                    execution_context_id = Some(raw[start..i].parse().ok()?);
                }
            }
            "arguments" => {
                if (seen & 8) != 0 {
                    return None;
                }
                seen |= 8;
                let end = msg::skip_json_value(b, i, 0)?;
                arguments_raw = Some(&raw[i..end]);
                i = end;
            }
            "returnByValue" => {
                if (seen & 16) != 0 {
                    return None;
                }
                seen |= 16;
                let (v, end) = parse_bool(b, i)?;
                return_by_value = v;
                i = end;
            }
            "awaitPromise" => {
                if (seen & 32) != 0 {
                    return None;
                }
                seen |= 32;
                let (v, end) = parse_bool(b, i)?;
                await_promise = v;
                i = end;
            }
            "objectGroup" => {
                if (seen & 64) != 0 {
                    return None;
                }
                seen |= 64;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (v, end) = msg::scan_plain_str(raw, i)?;
                    object_group = Some(v);
                    i = end;
                }
            }
            "generatePreview" => {
                if (seen & 128) != 0 {
                    return None;
                }
                seen |= 128;
                let (v, end) = parse_bool(b, i)?;
                generate_preview = v;
                i = end;
            }
            "userGesture" => {
                if (seen & 256) != 0 {
                    return None;
                }
                seen |= 256;
                let (v, end) = parse_bool(b, i)?;
                user_gesture = v;
                i = end;
            }
            _ => {
                i = msg::skip_json_value(b, i, 0)?;
            }
        }
        i = msg::skip_json_ws(b, i);
        match b.get(i) {
            Some(&b',') => i = msg::skip_json_ws(b, i + 1),
            Some(&b'}') => {
                i = msg::skip_json_ws(b, i + 1);
                break;
            }
            _ => return None,
        }
    }
    if i != b.len() {
        return None;
    }
    let arguments = match arguments_raw {
        Some(s) if s == "[]" => Vec::new(),
        Some(s) => serde_json::from_str::<Vec<CallArgument>>(s).ok()?,
        None => Vec::new(),
    };
    Some(CallFunctionOnParams {
        function_declaration: function_declaration?,
        object_id: object_id.map(Cow::Borrowed),
        execution_context_id,
        arguments,
        return_by_value,
        await_promise,
        object_group: object_group.map(Cow::Borrowed),
        generate_preview,
        user_gesture,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetPropertiesParams<'a> {
    #[serde(borrow)]
    object_id: Cow<'a, str>,
    #[serde(default)]
    own_properties: bool,
    #[serde(default)]
    accessor_properties_only: bool,
    #[serde(default)]
    non_indexed_properties_only: bool,
    #[serde(default)]
    generate_preview: bool,
}

#[derive(Serialize)]
struct InternalPropertyDescriptor {
    name: Cow<'static, str>,
    value: RemoteObject,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PropertyDescriptor {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<RemoteObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    writable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    get: Option<RemoteObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    set: Option<RemoteObject>,
    configurable: bool,
    enumerable: bool,
    is_own: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<RemoteObject>,
}

#[inline]
fn is_canonical_u32_index(s: &str) -> bool {
    let b = s.as_bytes();
    match b {
        [b'0'] => true,
        [b'1'..=b'9', rest @ ..] => rest.iter().all(u8::is_ascii_digit) && s.parse::<u32>().is_ok(),
        _ => false,
    }
}

fn iife_function_source(expr: &str) -> Option<&str> {
    let t = expr.trim();
    if t.ends_with(")()")
        && (t.starts_with("(() =>")
            || t.starts_with("(()=>{")
            || t.starts_with("(async () =>")
            || t.starts_with("(async()=>{")
            || t.starts_with("(function(")
            || t.starts_with("(function ("))
    {
        Some(&t[1..t.len() - 3])
    } else {
        None
    }
}

impl EngineHost {
    pub(super) fn runtime_domain(
        &mut self,
        action: &str,
        cmd: &PageCommand<'_, '_>,
    ) -> CdpResult<Option<serde_json::Value>> {
        match action {
            "enable" => {
                self.session_mut(cmd.session_id)?.runtime_enabled = true;
                self.update_runtime_wanted();
                self.announce_contexts(cmd.page, cmd.session_id);
                Ok(Some(json!({})))
            }
            "disable" => {
                self.session_mut(cmd.session_id)?.runtime_enabled = false;
                self.update_runtime_wanted();
                Ok(Some(json!({})))
            }
            // Defined in the page's matching realms now and in every new one
            // (before init scripts); calls come back as Runtime.bindingCalled.
            "addBinding" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P {
                    name: String,
                    execution_context_id: Option<ExecutionContextId>,
                    execution_context_name: Option<String>,
                }
                let p: P = cmd.command.params()?;
                if p.name.is_empty() {
                    return Err(CdpError::invalid_params("binding name must not be empty"));
                }
                if p.execution_context_id.is_some() && p.execution_context_name.is_some() {
                    return Err(CdpError::invalid_params(
                        "executionContextName is mutually exclusive with executionContextId",
                    ));
                }
                if let Some(id) = p.execution_context_id {
                    // Deprecated in Chrome: that context only, not kept.
                    let realm = self.target_realm(cmd.page, Some(id))?;
                    realm.scope().and_then(|s| s.install_binding(&p.name)).map_err(remote::js_to_cdp)?;
                } else {
                    let pid = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
                    let binding = pyro_browser::Binding { name: p.name.clone(), world: p.execution_context_name };
                    self.thread.browser.add_binding(pid, binding);
                }
                let session = self.session_mut(cmd.session_id)?;
                if !session.bindings.contains(&p.name) {
                    session.bindings.push(p.name);
                }
                Ok(Some(json!({})))
            }
            "removeBinding" => {
                #[derive(Deserialize)]
                struct P {
                    name: String,
                }
                let name = cmd.command.params::<P>()?.name;
                self.session_mut(cmd.session_id)?.bindings.retain(|b| *b != name);
                // Other sessions of the page may still use it.
                if self.sessions_of(cmd.page, |s| s.bindings.contains(&name)).is_empty() {
                    let pid = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
                    self.thread.browser.remove_binding(pid, &name);
                }
                Ok(Some(json!({})))
            }
            // No async stacks are recorded (console calls carry their
            // synchronous stack regardless).
            "setAsyncCallStackDepth" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                #[allow(dead_code)]
                struct P {
                    max_depth: i64,
                }
                cmd.command.params::<P>()?;
                Ok(Some(json!({})))
            }
            // A script running when it arrives was already stopped by the
            // connection's watchdog check (conn.rs `check_during_script`),
            // its evaluation answered "Execution was terminated".
            "terminateExecution" => Ok(Some(json!({}))),
            // JavaScriptCore's public API has no heap iteration (V8's
            // inspector walks the heap for this).
            "queryObjects" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct P {
                    prototype_object_id: String,
                }
                let id = cmd.command.params::<P>()?.prototype_object_id;
                let handles = self.sessions.get(cmd.session_id).ok_or_else(|| CdpError::server("session is gone"))?;
                let (context, handle) = {
                    let table = handles.handles.borrow();
                    let (context, handle) =
                        table.get(&id).map_err(|_| CdpError::server("Could not find object with given id"))?;
                    (context, handle.clone())
                };
                let realm = self.target_realm(cmd.page, Some(context))?;
                let scope = realm.scope().map_err(remote::js_to_cdp)?;
                if !handle.get(&scope).is_object() {
                    return Err(CdpError::server("Prototype should be instance of Object"));
                }
                Err(CdpError::server("Runtime.queryObjects is not supported: JavaScriptCore exposes no heap iteration"))
            }
            "evaluate" => self.evaluate(cmd).map(|()| None),
            "callFunctionOn" => self.call_function_on(cmd).map(|()| None),
            "getProperties" => self.get_properties(cmd).map(|()| None),
            "releaseObject" => {
                let id = match cmd.command.raw_params().and_then(|r| msg::parse_single_string_param(r.get(), "objectId")) {
                    Some(id) => Cow::Borrowed(id),
                    None => {
                        #[derive(Deserialize)]
                        #[serde(rename_all = "camelCase")]
                        struct P<'a> {
                            #[serde(borrow)]
                            object_id: Cow<'a, str>,
                        }
                        cmd.command.params_borrowed::<P<'_>>()?.object_id
                    }
                };
                // Drop the handle outside the borrow: releasing may run GC work.
                let released = self.session_mut(cmd.session_id)?.handles.borrow_mut().release(&id);
                drop(released);
                self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
                Ok(None)
            }
            "releaseObjectGroup" => {
                let group =
                    match cmd.command.raw_params().and_then(|r| msg::parse_single_string_param(r.get(), "objectGroup")) {
                        Some(g) => Cow::Borrowed(g),
                        None => {
                            #[derive(Deserialize)]
                            #[serde(rename_all = "camelCase")]
                            struct P<'a> {
                                #[serde(borrow)]
                                object_group: Cow<'a, str>,
                            }
                            cmd.command.params_borrowed::<P<'_>>()?.object_group
                        }
                    };
                self.session_mut(cmd.session_id)?.handles.borrow_mut().release_group(&group);
                self.collector.push(Queued::Frame(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id))));
                Ok(None)
            }
            _ => Err(CdpError::unsupported(&cmd.command.method)),
        }
    }

    pub(crate) fn session_mut(&mut self, session_id: &str) -> CdpResult<&mut super::Session> {
        self.sessions.get_mut(session_id).ok_or_else(|| CdpError::new(-32001, "Session with given id not found."))
    }

    /// `Runtime.executionContextCreated` for every live realm of the page.
    pub(super) fn announce_contexts(&self, page: PageKey, session_id: &str) {
        let Some(state) = self.pages.get(&page) else { return };
        for info in self.thread.browser.frames(state.id) {
            let Some(realms) = self.thread.browser.with_frame(state.id, &info.id, |f| f.realms.clone()) else {
                continue;
            };
            for r in &realms {
                #[derive(Serialize)]
                struct ContextCreated<'a> {
                    context: &'a ContextDescription<'a>,
                }
                let origin = r.realm.origin().unwrap_or_default();
                let context = context_description(r.realm.id(), r.world.as_deref(), &origin, &info.id.0);
                self.event("Runtime.executionContextCreated", &ContextCreated { context: &context }, session_id);
            }
        }
    }

    pub(super) fn target_realm(&self, page: PageKey, context: Option<ExecutionContextId>) -> CdpResult<Realm> {
        let not_found = || CdpError::server("Cannot find context with specified id");
        match context {
            Some(id) => {
                let realm = u32::try_from(id).map(RealmId).map_err(|_| not_found())?;
                self.realm(page, realm).ok_or_else(not_found)
            }
            None => self.main_realm(page).ok_or_else(not_found),
        }
    }

    fn reply_for(
        &self,
        cmd: &PageCommand<'_, '_>,
        by_value: bool,
        preview: bool,
        group: Option<Rc<str>>,
        realm: &Realm,
    ) -> CdpResult<Reply> {
        let session = self.sessions.get(cmd.session_id).ok_or_else(|| CdpError::server("session is gone"))?;
        Ok(Reply {
            collector: self.collector.clone(),
            session_id: cmd.session_id.to_owned(),
            id: cmd.command.id,
            by_value,
            preview,
            group,
            context: context_id(realm.id()),
            handles: Rc::downgrade(&session.handles),
            done: Cell::new(false),
        })
    }

    fn evaluate(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<()> {
        let p: EvaluateParams<'_> = match cmd.command.raw_params().and_then(|r| fast_parse_evaluate(r.get())) {
            Some(p) => p,
            None => cmd.command.params_borrowed()?,
        };
        let realm = self.target_realm(cmd.page, p.context_id)?;
        let context = context_id(realm.id());
        let handles =
            self.sessions.get(cmd.session_id).ok_or_else(|| CdpError::server("session is gone"))?.handles.clone();
        let exception_id = self.next_exception_id();
        let scope = realm.scope().map_err(remote::js_to_cdp)?;
        let eval = crate::perf::span("js.eval");
        // DevTools evaluation is exempt from the page's Trusted Types eval/Function checks, as
        // Chrome exempts it from CSP: a driver's own code compiles on enforcing pages too.
        let evaluated = with_user_gesture(&scope, p.user_gesture, || {
            scope.compile_exempt(|| {
                if let Some(fn_src) = iife_function_source(&p.expression) {
                    if let Some(res) = scope.try_call_iife(fn_src) {
                        return res;
                    }
                }
                scope.eval(&p.expression, None, 1)
            })
        });
        drop(eval);
        match evaluated {
            Ok(value) => {
                if !p.await_promise || !is_thenable(value) {
                    let describe = crate::perf::span("remote.describe");
                    let result = remote::describe(&scope, value, p.return_by_value).map(|mut d| {
                        if p.generate_preview && d.keep.is_some() {
                            remote::add_preview(&scope, value, &mut d.remote);
                        }
                        d
                    });
                    drop(describe);
                    let _t = crate::perf::span("remote.register+reply");
                    match result.and_then(|d| remote::register(d, &handles, context, p.object_group.as_deref())) {
                        Ok(remote) => self.collector.push(Queued::Frame(fast_remote_result_frame(
                            cmd.command.id,
                            &remote,
                            cmd.session_id,
                        ))),
                        Err(e) => self.collector.push(Queued::Frame(msg::error_frame(
                            Some(cmd.command.id),
                            &e,
                            Some(cmd.session_id),
                        ))),
                    }
                } else {
                    let group = p.object_group.as_deref().map(Rc::from);
                    let reply = self.reply_for(cmd, p.return_by_value, p.generate_preview, group, &realm)?;
                    reply.settle(&self.pending, &scope, value, true, exception_id);
                }
            }
            Err(pyro_js::JsError::Terminated) => {
                self.collector.push(Queued::Frame(msg::error_frame(
                    Some(cmd.command.id),
                    &terminated(),
                    Some(cmd.session_id),
                )));
            }
            Err(error) => {
                let details = remote::exception_details(&scope, &error.details(&scope), exception_id, Some(context));
                let result = details.exception.clone().unwrap_or_else(RemoteObject::undefined);
                self.collector.push(Queued::Frame(msg::result_frame(
                    cmd.command.id,
                    &ResultBody { result: &result, exception_details: Some(&details) },
                    Some(cmd.session_id),
                )));
            }
        }
        Ok(())
    }

    fn call_function_on(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<()> {
        let p: CallFunctionOnParams<'_> = match cmd.command.raw_params().and_then(|r| fast_parse_call_function_on(r.get())) {
            Some(p) => p,
            None => {
                let s: SerdeCallFunctionOnParams<'_> = cmd.command.params_borrowed()?;
                CallFunctionOnParams {
                    function_declaration: s.function_declaration.get(),
                    object_id: s.object_id,
                    execution_context_id: s.execution_context_id,
                    arguments: s.arguments,
                    return_by_value: s.return_by_value,
                    await_promise: s.await_promise,
                    object_group: s.object_group,
                    generate_preview: s.generate_preview,
                    user_gesture: s.user_gesture,
                }
            }
        };
        let handles =
            self.sessions.get(cmd.session_id).ok_or_else(|| CdpError::server("session is gone"))?.handles.clone();
        // The target object decides the realm (and, unless overridden, the
        // object group, which CDP says is inherited); otherwise executionContextId.
        let (realm, this, inherited_group) = match &p.object_id {
            Some(object_id) => {
                let table = handles.borrow();
                let found = table.lookup(object_id)?;
                let (context, this, group) = (found.context, found.handle.clone(), found.group.cloned());
                drop(table);
                (self.target_realm(cmd.page, Some(context))?, Some(this), group)
            }
            None if p.execution_context_id.is_some() => {
                (self.target_realm(cmd.page, p.execution_context_id)?, None, None)
            }
            None => return Err(CdpError::invalid_params("Either objectId or executionContextId must be specified")),
        };
        let context = context_id(realm.id());
        let exception_id = self.next_exception_id();
        let scope = realm.scope().map_err(remote::js_to_cdp)?;
        // Arguments live on the heap while the function source is compiled
        // and called, so they must be GC roots (docs/ARCHITECTURE.md rule 1).
        let mut args = RootedVec::new();
        for arg in &p.arguments {
            let value = remote::argument(&scope, arg, &handles, context)?;
            args.push(&scope, value);
        }
        let call = crate::perf::span("js.call_function");
        let called = with_user_gesture(&scope, p.user_gesture, || {
            scope.compile_exempt(|| {
                scope.call_function_rooted_raw(
                    p.function_declaration,
                    || {
                        serde_json::from_str::<String>(p.function_declaration)
                            .map_err(|e| CdpError::invalid_params(format!("Invalid parameters: {e}")))
                    },
                    this.as_deref(),
                    &args,
                )
            })
        })?;
        drop(call);
        match called {
            Ok(value) => {
                if !p.await_promise || !is_thenable(value) {
                    let describe = crate::perf::span("remote.describe");
                    let result = remote::describe(&scope, value, p.return_by_value).map(|mut d| {
                        if p.generate_preview && d.keep.is_some() {
                            remote::add_preview(&scope, value, &mut d.remote);
                        }
                        d
                    });
                    drop(describe);
                    let group_ref = p.object_group.as_deref().or(inherited_group.as_deref());
                    let _t = crate::perf::span("remote.register+reply");
                    match result.and_then(|d| remote::register(d, &handles, context, group_ref)) {
                        Ok(remote) => self.collector.push(Queued::Frame(fast_remote_result_frame(
                            cmd.command.id,
                            &remote,
                            cmd.session_id,
                        ))),
                        Err(e) => self.collector.push(Queued::Frame(msg::error_frame(
                            Some(cmd.command.id),
                            &e,
                            Some(cmd.session_id),
                        ))),
                    }
                } else {
                    let group = p.object_group.as_deref().map(Rc::from).or(inherited_group);
                    let reply = self.reply_for(cmd, p.return_by_value, p.generate_preview, group, &realm)?;
                    reply.settle(&self.pending, &scope, value, true, exception_id);
                }
            }
            Err(pyro_js::JsError::Terminated) => {
                self.collector.push(Queued::Frame(msg::error_frame(
                    Some(cmd.command.id),
                    &terminated(),
                    Some(cmd.session_id),
                )));
            }
            Err(error) => {
                let details = remote::exception_details(&scope, &error.details(&scope), exception_id, Some(context));
                let result = details.exception.clone().unwrap_or_else(RemoteObject::undefined);
                self.collector.push(Queued::Frame(msg::result_frame(
                    cmd.command.id,
                    &ResultBody { result: &result, exception_details: Some(&details) },
                    Some(cmd.session_id),
                )));
            }
        }
        Ok(())
    }

    fn get_properties(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<()> {
        let p: GetPropertiesParams<'_> = cmd.command.params_borrowed()?;
        let handles =
            self.sessions.get(cmd.session_id).ok_or_else(|| CdpError::server("session is gone"))?.handles.clone();
        let (context, parent, group) = {
            let table = handles.borrow();
            let found = table.lookup(&p.object_id)?;
            (found.context, found.handle.clone(), found.group.cloned())
        };
        let realm = self.target_realm(cmd.page, Some(context))?;
        let scope = realm.scope().map_err(remote::js_to_cdp)?;
        let object = parent.get(&scope);
        let object = object.as_object().ok_or_else(|| CdpError::server("Value with given id is not an object"))?;
        let describe = |v: Value<'_>| -> CdpResult<Described> {
            let mut d = remote::describe(&scope, v, false)?;
            if p.generate_preview && d.keep.is_some() {
                remote::add_preview(&scope, v, &mut d.remote);
            }
            Ok(d)
        };
        let flat = scope.own_properties_flat(object, p.own_properties).map_err(remote::js_to_cdp)?;
        let len = flat.get_atom("length").and_then(|l| l.to_number()).map_err(remote::js_to_cdp)? as u32;
        #[derive(Clone, Copy)]
        enum PropSlot {
            Value,
            Get,
            Set,
            Symbol,
        }
        let mut result: Vec<PropertyDescriptor> = Vec::with_capacity((len / 3) as usize);
        let mut pending_handles: Vec<(usize, PropSlot, Persistent)> = Vec::new();
        let mut idx = 0u32;
        while idx + 1 < len {
            let name_idx = idx;
            let flags = flat.get_index(idx + 1).and_then(|v| v.to_number()).map_err(remote::js_to_cdp)? as u32;
            idx += 2;
            let has_val = (flags & 16) != 0;
            let has_get = (flags & 32) != 0;
            let has_set = (flags & 64) != 0;
            let has_sym = (flags & 128) != 0;
            let val_idx = if has_val { let i = idx; idx += 1; Some(i) } else { None };
            let get_idx = if has_get { let i = idx; idx += 1; Some(i) } else { None };
            let set_idx = if has_set { let i = idx; idx += 1; Some(i) } else { None };
            let sym_idx = if has_sym { let i = idx; idx += 1; Some(i) } else { None };
            let is_accessor = has_get || has_set;
            if p.accessor_properties_only && !is_accessor {
                continue;
            }
            let name = flat.get_index(name_idx).ok().and_then(|n| n.as_string()).unwrap_or_default();
            if p.non_indexed_properties_only && !has_sym && is_canonical_u32_index(&name) {
                continue;
            }
            let prop_i = result.len();
            let value = if let Some(i) = val_idx {
                let d = describe(flat.get_index(i).map_err(remote::js_to_cdp)?)?;
                if let Some(keep) = d.keep {
                    pending_handles.push((prop_i, PropSlot::Value, keep));
                }
                Some(d.remote)
            } else {
                None
            };
            let get = if let Some(i) = get_idx {
                let d = describe(flat.get_index(i).map_err(remote::js_to_cdp)?)?;
                if let Some(keep) = d.keep {
                    pending_handles.push((prop_i, PropSlot::Get, keep));
                }
                Some(d.remote)
            } else if is_accessor {
                Some(RemoteObject::undefined())
            } else {
                None
            };
            let set = if let Some(i) = set_idx {
                let d = describe(flat.get_index(i).map_err(remote::js_to_cdp)?)?;
                if let Some(keep) = d.keep {
                    pending_handles.push((prop_i, PropSlot::Set, keep));
                }
                Some(d.remote)
            } else if is_accessor {
                Some(RemoteObject::undefined())
            } else {
                None
            };
            let symbol = if let Some(i) = sym_idx {
                let d = describe(flat.get_index(i).map_err(remote::js_to_cdp)?)?;
                if let Some(keep) = d.keep {
                    pending_handles.push((prop_i, PropSlot::Symbol, keep));
                }
                Some(d.remote)
            } else {
                None
            };
            result.push(PropertyDescriptor {
                name,
                value,
                writable: (!is_accessor).then(|| (flags & 1) != 0),
                get,
                set,
                configurable: (flags & 2) != 0,
                enumerable: (flags & 4) != 0,
                is_own: (flags & 8) != 0,
                symbol,
            });
        }
        // Internal slots ([[Prototype]], [[PrimitiveValue]], [[Entries]],
        // a promise's state); not with accessorPropertiesOnly, as Chrome.
        let mut internal_properties: Vec<InternalPropertyDescriptor> = Vec::new();
        let mut internal_handles: Vec<(usize, Persistent)> = Vec::new();
        if !p.accessor_properties_only {
            if scope.is_plain_object(object.value()) {
                let d = describe(object.prototype())?;
                if let Some(keep) = d.keep {
                    internal_handles.push((0, keep));
                }
                internal_properties.push(InternalPropertyDescriptor {
                    name: Cow::Borrowed("[[Prototype]]"),
                    value: d.remote,
                });
            } else {
                let pairs = scope.internal_properties(object, true).map_err(remote::js_to_cdp)?;
                let n = pairs.get_atom("length").and_then(|l| l.to_number()).map_err(remote::js_to_cdp)? as u32;
                for i in 0..n {
                    let Some(pair) = pairs.get_index(i).ok().and_then(|v| v.as_object()) else { continue };
                    let name = pair.get_index(0).ok().and_then(|n| n.as_string()).unwrap_or_default();
                    let value = pair.get_index(1).map_err(remote::js_to_cdp)?;
                    let d = describe(value)?;
                    if let Some(keep) = d.keep {
                        internal_handles.push((internal_properties.len(), keep));
                    }
                    internal_properties.push(InternalPropertyDescriptor { name: Cow::Owned(name), value: d.remote });
                }
                if let Some((state, res)) = remote::promise_state(&scope, object.value()) {
                    let d = describe(scope.string(&state))?;
                    internal_properties.push(InternalPropertyDescriptor {
                        name: Cow::Borrowed("[[PromiseState]]"),
                        value: d.remote,
                    });
                    if let Some(res) = res {
                        let d = describe(res.get(&scope))?;
                        if let Some(keep) = d.keep {
                            internal_handles.push((internal_properties.len(), keep));
                        }
                        internal_properties.push(InternalPropertyDescriptor {
                            name: Cow::Borrowed("[[PromiseResult]]"),
                            value: d.remote,
                        });
                    }
                }
            }
        }
        if !pending_handles.is_empty() || !internal_handles.is_empty() {
            let group_ref = group.as_deref();
            let mut table = handles.borrow_mut();
            // Property handles inherit the object's group (CDP semantics).
            for (prop_i, slot, keep) in pending_handles {
                let id = table.insert(context, group_ref, Rc::new(keep))?;
                let target = match slot {
                    PropSlot::Value => result[prop_i].value.as_mut(),
                    PropSlot::Get => result[prop_i].get.as_mut(),
                    PropSlot::Set => result[prop_i].set.as_mut(),
                    PropSlot::Symbol => result[prop_i].symbol.as_mut(),
                };
                if let Some(remote) = target {
                    remote.object_id = Some(id);
                }
            }
            for (idx, keep) in internal_handles {
                let id = table.insert(context, group_ref, Rc::new(keep))?;
                internal_properties[idx].value.object_id = Some(id);
            }
        }
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct GetPropertiesResult {
            result: Vec<PropertyDescriptor>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            internal_properties: Vec<InternalPropertyDescriptor>,
        }
        self.collector.push(Queued::Frame(msg::result_frame(
            cmd.command.id,
            &GetPropertiesResult { result, internal_properties },
            Some(cmd.session_id),
        )));
        Ok(())
    }

    fn next_exception_id(&mut self) -> i64 {
        let id = self.next_exception_id;
        self.next_exception_id += 1;
        id
    }

    /// `Runtime.bindingCalled` to the page's sessions that added the binding.
    pub(super) fn on_binding_called(&mut self, page: PageKey, realm_id: RealmId, name: String, payload: String) {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Params<'a> {
            name: &'a str,
            payload: &'a str,
            execution_context_id: ExecutionContextId,
        }
        let params = Params { name: &name, payload: &payload, execution_context_id: context_id(realm_id) };
        self.event_to_page(page, |s| s.bindings.contains(&name), "Runtime.bindingCalled", &params);
    }

    pub(super) fn on_console(
        &mut self,
        page: PageKey,
        realm_id: RealmId,
        level: ConsoleLevel,
        args: Vec<Persistent>,
        timestamp: f64,
        stack: Option<String>,
    ) {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ConsoleParams<'a> {
            #[serde(rename = "type")]
            ty: &'static str,
            args: &'a [RemoteObject],
            execution_context_id: i64,
            timestamp: f64,
            #[serde(skip_serializing_if = "Option::is_none")]
            stack_trace: Option<&'a crate::runtime_protocol::StackTrace>,
        }

        let sessions = self.sessions_of(page, |s| s.runtime_enabled);
        if sessions.is_empty() {
            return;
        }
        let Some(realm) = self.realm(page, realm_id) else { return };
        let Ok(scope) = realm.scope() else { return };
        let context = context_id(realm_id);
        let stack_trace = stack.as_deref().map(console_stack);

        if sessions.len() == 1 {
            let session_id = &sessions[0];
            let Some(session) = self.sessions.get(session_id) else { return };
            let handles = session.handles.clone();
            let mut remote_args = Vec::with_capacity(args.len());
            for arg in &args {
                let value = arg.get(&scope);
                let remote = remote::describe(&scope, value, false)
                    .map(|mut d| {
                        if d.keep.is_some() {
                            remote::add_preview(&scope, value, &mut d.remote);
                        }
                        d
                    })
                    .and_then(|d| remote::register(d, &handles, context, None))
                    .unwrap_or_else(|_| RemoteObject::undefined());
                remote_args.push(remote);
            }
            let params = ConsoleParams {
                ty: level.cdp_type(),
                args: &remote_args,
                execution_context_id: context,
                timestamp,
                stack_trace: stack_trace.as_ref(),
            };
            self.event("Runtime.consoleAPICalled", &params, session_id);
            return;
        }

        // Described once for every session; objects carry a preview, as in
        // Chrome (Playwright renders console text for objects from it).
        let described: Vec<Option<(RemoteObject, Option<Rc<Persistent>>)>> = args
            .iter()
            .map(|arg| {
                let value = arg.get(&scope);
                let mut d = remote::describe(&scope, value, false).ok()?;
                if d.keep.is_some() {
                    remote::add_preview(&scope, value, &mut d.remote);
                }
                Some((d.remote, d.keep.map(Rc::new)))
            })
            .collect();
        for session_id in sessions {
            let Some(session) = self.sessions.get(&session_id) else { continue };
            let handles = session.handles.clone();
            let mut remote_args = Vec::with_capacity(args.len());
            for d in &described {
                let remote = d
                    .clone()
                    .ok_or_else(|| CdpError::server("unconvertible"))
                    .and_then(|(remote, keep)| remote::register_shared(remote, keep, &handles, context, None));
                remote_args.push(remote.unwrap_or_else(|_| RemoteObject::undefined()));
            }
            let params = ConsoleParams {
                ty: level.cdp_type(),
                args: &remote_args,
                execution_context_id: context,
                timestamp,
                stack_trace: stack_trace.as_ref(),
            };
            self.event("Runtime.consoleAPICalled", &params, &session_id);
        }
    }

    pub(super) fn on_exception(&mut self, page: PageKey, realm_id: RealmId, exception: JsException, timestamp: f64) {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ExceptionThrownParams<'a> {
            timestamp: f64,
            exception_details: &'a crate::runtime_protocol::ExceptionDetails,
        }

        let sessions = self.sessions_of(page, |s| s.runtime_enabled);
        if sessions.is_empty() {
            return;
        }
        let Some(realm) = self.realm(page, realm_id) else { return };
        let Ok(scope) = realm.scope() else { return };
        let exception_id = self.next_exception_id();
        let details = remote::exception_details(&scope, &exception, exception_id, Some(context_id(realm_id)));
        let params = ExceptionThrownParams { timestamp, exception_details: &details };
        self.event_to("Runtime.exceptionThrown", &params, &sessions);
    }
}

fn terminated() -> CdpError {
    CdpError::server("Execution was terminated")
}

/// `Runtime.StackTrace` of a console call from the stack captured inside
/// it (helpers.js `stack`): the frames above the console method's own
/// native frame (the capturing helper's and the method's are dropped).
pub(super) fn console_stack(stack: &str) -> crate::runtime_protocol::StackTrace {
    // The helper's frame, then the console method's native one; matched by
    // location, never by function name.
    let lines: Vec<&str> = stack.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.iter().position(|l| l.ends_with("@[native code]")).map_or(1, |i| i + 1);
    let rest = lines[start.min(lines.len())..].join("\n");
    crate::runtime_protocol::StackTrace { call_frames: crate::runtime_protocol::parse_jsc_stack(&rest) }
}
