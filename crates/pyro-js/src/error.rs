//! Errors crossing the Rust/JavaScript boundary.

use crate::persistent::Persistent;
use crate::realm::Scope;
use crate::string::JsString;
use crate::value::{Object, Value};
use pyro_jsc_sys as sys;
use std::borrow::Cow;
use std::ptr;

pub type JsResult<T> = Result<T, JsError>;

/// An error raised by native code or a JavaScript exception being propagated.
///
/// Binding callbacks return `JsResult`; the runtime converts `Err` into a thrown
/// JavaScript exception of the matching type (`DOMException` for `Dom`).
///
/// Two words: every payload is one word (messages and the thrown value are
/// boxed), so `JsResult<JSValueRef>` and `JsResult<Value>` fit two registers
/// and the several dispatch layers of a DOM call hand results back without
/// copying them through the stack. Errors are the cold path; the box costs
/// nothing on the way to a result.
#[derive(Debug, Clone)]
pub enum JsError {
    Type(Message),
    Range(Message),
    Syntax(Message),
    Reference(Message),
    /// A `DOMException` with a WebIDL error name (e.g. `NotFoundError`).
    Dom(Box<DomError>),
    /// A JavaScript value that was thrown and must be rethrown unchanged.
    Thrown(Box<Persistent>),
    /// Execution was terminated (watchdog / `Runtime.terminateExecution`).
    Terminated,
    /// The realm that owns the callee was disposed (e.g. navigated away).
    ContextDestroyed,
    /// A capability the running JavaScriptCore does not provide (a reference
    /// to the name, which keeps the variant one word).
    Unsupported(&'static &'static str),
}

/// The name and message of a `DOMException` ([`JsError::Dom`]).
#[derive(Debug, Clone)]
pub struct DomError {
    pub name: Cow<'static, str>,
    pub message: String,
}

/// The message of a [`JsError`]: a string behind one thin pointer so
/// `JsResult<JSValueRef>` fits two registers. Static messages (such as
/// `"Illegal invocation"`) use a tagged pointer to a `&'static &'static str`
/// or `Box<str>`? No: keeping a single `Box<String>` guarantees 8 bytes;
/// wait — see [`Message::from_static`].
///
/// Representation: LSB 0 = `Box<String>` (aligned to 8 bytes), LSB 1 =
/// `&'static &'static str` (aligned to 8 bytes, tag bit 1). Both are 1 word
/// and `NonNull`, so `JsError` stays 16 bytes and static messages never allocate.
pub struct Message(std::ptr::NonNull<u8>);

impl Message {
    #[inline]
    fn is_static(&self) -> bool {
        (self.0.as_ptr() as usize) & 1 != 0
    }

    #[inline]
    pub fn from_static(s: &'static &'static str) -> Message {
        let ptr = (s as *const &'static str).cast::<u8>().wrapping_add(1);
        // SAFETY: `s` is a valid aligned non-null reference; adding 1 keeps it non-null.
        Message(unsafe { std::ptr::NonNull::new_unchecked(ptr.cast_mut()) })
    }

    pub fn into_string(self) -> String {
        if self.is_static() {
            self.as_str().to_owned()
        } else {
            let ptr = self.0.as_ptr() as *mut String;
            std::mem::forget(self);
            // SAFETY: non-static `Message` owns a `Box<String>`.
            unsafe { *Box::from_raw(ptr) }
        }
    }

    #[inline]
    pub(crate) fn as_static(&self) -> Option<&'static str> {
        if self.is_static() {
            let ptr = ((self.0.as_ptr() as usize) & !1) as *const &'static str;
            // SAFETY: static `Message` points to a `&'static &'static str`.
            Some(unsafe { *ptr })
        } else {
            None
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        if self.is_static() {
            let ptr = ((self.0.as_ptr() as usize) & !1) as *const &'static str;
            // SAFETY: static `Message` points to a `&'static &'static str`.
            unsafe { *ptr }
        } else {
            // SAFETY: non-static `Message` points to an owned `Box<String>`.
            unsafe { &*(self.0.as_ptr() as *const String) }
        }
    }
}

impl Clone for Message {
    fn clone(&self) -> Self {
        if self.is_static() {
            Message(self.0)
        } else {
            Message::from(self.as_str().to_owned())
        }
    }
}

impl Drop for Message {
    fn drop(&mut self) {
        if !self.is_static() {
            // SAFETY: non-static `Message` owns a `Box<String>`.
            unsafe { drop(Box::from_raw(self.0.as_ptr() as *mut String)) };
        }
    }
}

impl PartialEq for Message {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Message {}

impl From<String> for Message {
    fn from(s: String) -> Message {
        let ptr = Box::into_raw(Box::new(s)) as *mut u8;
        debug_assert!((ptr as usize) & 1 == 0);
        // SAFETY: `Box::into_raw` is non-null.
        Message(unsafe { std::ptr::NonNull::new_unchecked(ptr) })
    }
}

impl From<&str> for Message {
    fn from(s: &str) -> Message {
        Message::from(s.to_owned())
    }
}

impl From<Cow<'_, str>> for Message {
    fn from(s: Cow<'_, str>) -> Message {
        Message::from(s.into_owned())
    }
}

impl From<Message> for String {
    fn from(m: Message) -> String {
        m.into_string()
    }
}

impl std::ops::Deref for Message {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Message {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for Message {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Message {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl std::fmt::Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

// Two registers: see the type's documentation.
const _: () = assert!(std::mem::size_of::<JsResult<sys::JSValueRef>>() == 16);

impl JsError {
    pub fn dom(name: &'static str, message: impl Into<String>) -> JsError {
        JsError::Dom(Box::new(DomError { name: Cow::Borrowed(name), message: message.into() }))
    }

    /// A `DOMException` whose name is decided at run time.
    pub fn dom_named(name: impl Into<Cow<'static, str>>, message: impl Into<String>) -> JsError {
        JsError::Dom(Box::new(DomError { name: name.into(), message: message.into() }))
    }

    /// Wraps a thrown JavaScript value ([`JsError::Thrown`]).
    pub fn thrown(value: Persistent) -> JsError {
        JsError::Thrown(Box::new(value))
    }

    /// The `DOMException` name and message of a [`JsError::Dom`].
    pub fn dom_error(&self) -> Option<&DomError> {
        match self {
            JsError::Dom(e) => Some(e),
            _ => None,
        }
    }

    pub fn type_error(message: impl Into<String>) -> JsError {
        JsError::Type(Message::from(message.into()))
    }

    #[inline]
    pub(crate) fn illegal_invocation() -> JsError {
        static MSG: &str = "Illegal invocation";
        JsError::Type(Message::from_static(&MSG))
    }

    pub(crate) fn thrown_raw(ctx: sys::JSContextRef, exc: sys::JSValueRef) -> JsError {
        // SAFETY: exc is the live exception value JSC just produced on this thread.
        let p = unsafe { Persistent::from_raw(ctx, exc) };
        match p {
            Some(p) => JsError::thrown(p),
            None => JsError::Type("exception thrown without a live engine".into()),
        }
    }

    /// Materializes this error as a JavaScript value in `scope`'s realm.
    pub fn to_value<'s>(&self, scope: &Scope<'s>) -> Value<'s> {
        let make_msg = |idx: usize, ctor_name: &'static str, msg: &Message| -> Value<'s> {
            let raw_msg = match msg.as_static() {
                Some(s) => unsafe { sys::JSValueMakeString(scope.ctx(), crate::string::atom_raw(s)) },
                None => scope.string(msg).as_raw(),
            };
            let ctor = scope.realm_inner().error_ctor(idx);
            if !ctor.is_null() {
                let mut exc = ptr::null();
                // SAFETY: intrinsic error constructor kept alive by the realm's helpers;
                // constructing with a string runs no page script.
                let o = unsafe { sys::JSObjectCallAsConstructor(scope.ctx(), ctor, 1, &raw_msg, &mut exc) };
                if exc.is_null() && !o.is_null() {
                    return unsafe { Value::from_raw(scope.ctx(), o as sys::JSValueRef) };
                }
            }
            let msg_v = unsafe { Value::from_raw(scope.ctx(), raw_msg) };
            scope
                .global()
                .get_atom(ctor_name)
                .ok()
                .and_then(|c| c.as_object())
                .and_then(|c| c.construct(&[msg_v]).ok())
                .map(|o| o.value())
                .unwrap_or(msg_v)
        };
        let make_str = |ctor: &'static str, msg: &str| -> Value<'s> {
            scope
                .global()
                .get_atom(ctor)
                .ok()
                .and_then(|c| c.as_object())
                .and_then(|c| c.construct(&[scope.string(msg)]).ok())
                .map(|o| o.value())
                .unwrap_or_else(|| scope.string(msg))
        };
        match self {
            JsError::Type(m) => make_msg(0, "TypeError", m),
            JsError::Range(m) => make_msg(1, "RangeError", m),
            JsError::Syntax(m) => make_msg(2, "SyntaxError", m),
            JsError::Reference(m) => make_msg(3, "ReferenceError", m),
            JsError::Dom(e) => {
                let DomError { name, message } = &**e;
                let dom_exception = scope.realm_inner().dom_exception_ctor(scope);
                let quota = dom_exception.as_ref().filter(|_| name == "QuotaExceededError");
                quota
                    .and_then(|dom_exception| quota_exceeded_error_ctor(scope, dom_exception))
                    .and_then(|c| c.construct(&[scope.string(message)]).ok())
                    .or_else(|| {
                        dom_exception.and_then(|c| c.construct(&[scope.string(message), scope.string(name)]).ok())
                    })
                    .map(|o| o.value())
                    .unwrap_or_else(|| make_str("Error", &format!("{name}: {message}")))
            }
            JsError::Thrown(p) => p.get(scope),
            JsError::Terminated => make_str("Error", "Execution terminated"),
            JsError::ContextDestroyed => make_str("Error", "Execution context was destroyed."),
            JsError::Unsupported(what) => make_str("Error", &format!("Not supported by this engine build: {what}")),
        }
    }

    /// Structured details for reporting (CDP `exceptionDetails`, console).
    pub fn details(&self, scope: &Scope<'_>) -> JsException {
        let v = self.to_value(scope);
        JsException::from_value(scope, v)
    }
}

/// The realm's `QuotaExceededError` class (helpers.js), read from the global
/// like the `TypeError` and friends above: page script may replace the
/// binding, so only a constructor that still extends the realm's own
/// `DOMException` counts, else a plain DOMException of that name is thrown.
fn quota_exceeded_error_ctor<'s>(scope: &Scope<'s>, dom_exception: &Object<'s>) -> Option<Object<'s>> {
    let ctor = scope.global().get_atom("QuotaExceededError").ok()?.as_object()?;
    (ctor.is_constructor() && ctor.prototype().strict_equals(dom_exception.value())).then_some(ctor)
}

impl std::fmt::Display for JsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JsError::Type(m) => write!(f, "TypeError: {m}"),
            JsError::Range(m) => write!(f, "RangeError: {m}"),
            JsError::Syntax(m) => write!(f, "SyntaxError: {m}"),
            JsError::Reference(m) => write!(f, "ReferenceError: {m}"),
            JsError::Dom(e) => write!(f, "{}: {}", e.name, e.message),
            JsError::Thrown(_) => write!(f, "JavaScript exception"),
            JsError::Terminated => write!(f, "execution terminated"),
            JsError::ContextDestroyed => write!(f, "execution context was destroyed"),
            JsError::Unsupported(w) => write!(f, "unsupported: {w}"),
        }
    }
}

impl std::error::Error for JsError {}

/// A thrown JavaScript value plus the details JSC attaches to errors.
#[derive(Debug, Clone)]
pub struct JsException {
    /// `String(value)` for non-errors, `error.message` for errors.
    pub message: String,
    /// `error.name` when the value is an object with a string name.
    pub name: Option<String>,
    /// `error.stack` (JSC format: `fn@url:line:col` per line).
    pub stack: Option<String>,
    /// 1-based line (`error.line`).
    pub line: Option<u32>,
    /// 1-based column (`error.column`).
    pub column: Option<u32>,
    /// `error.sourceURL`.
    pub url: Option<String>,
    /// The thrown value itself.
    pub value: Option<Persistent>,
}

impl JsException {
    pub fn from_value(scope: &Scope<'_>, v: Value<'_>) -> JsException {
        let value = Some(Persistent::new(scope, v));
        let Some(o) = v.as_object() else {
            return JsException {
                message: v.to_string().unwrap_or_default(),
                name: None,
                stack: None,
                line: None,
                column: None,
                url: None,
                value,
            };
        };
        // Only read Error properties from actual Error objects (avoiding invoking user getters
        // on plain objects passed to `reportError()` or thrown directly).
        let is_error = scope
            .global()
            .get_atom("Error")
            .ok()
            .and_then(|e| e.as_object())
            .is_some_and(|ctor| {
                ctor.get_atom("isError")
                    .ok()
                    .and_then(|f| f.as_object())
                    .and_then(|f| f.call(Some(ctor), &[v]).ok())
                    .map(|r| r.to_bool())
                    .unwrap_or_else(|| v.instance_of(ctor).unwrap_or(false))
            });
        if !is_error {
            return JsException {
                message: v.to_string().unwrap_or_default(),
                name: None,
                stack: None,
                line: None,
                column: None,
                url: None,
                value,
            };
        }
        let str_prop = |o: &Object<'_>, k: &'static str| o.get_atom(k).ok().and_then(|p| p.as_string());
        let num_prop = |o: &Object<'_>, k: &'static str| {
            o.get_atom(k).ok().filter(|p| p.is_number()).and_then(|p| p.to_number().ok()).map(|n| n as u32)
        };
        JsException {
            message: str_prop(&o, "message").unwrap_or_else(|| v.to_string().unwrap_or_default()),
            name: str_prop(&o, "name"),
            stack: str_prop(&o, "stack"),
            line: num_prop(&o, "line"),
            column: num_prop(&o, "column"),
            url: str_prop(&o, "sourceURL"),
            value,
        }
    }

    /// `Name: message` as a browser would print it.
    pub fn text(&self) -> String {
        match &self.name {
            Some(n) if !self.message.is_empty() => format!("{n}: {}", self.message),
            Some(n) => n.clone(),
            None => self.message.clone(),
        }
    }
}

/// Writes `err` into a callback's exception out-parameter.
///
/// # Safety
/// `exc` must be the exception pointer JSC passed to the current callback.
pub(crate) unsafe fn throw_into(scope: &Scope<'_>, err: &JsError, exc: *mut sys::JSValueRef) {
    if !exc.is_null() {
        unsafe { *exc = err.to_value(scope).raw };
    }
}

/// Throws a plain `Error` with `msg` when no realm scope is available.
///
/// # Safety
/// `ctx` must be live; `exc` as for [`throw_into`].
pub(crate) unsafe fn throw_message(ctx: sys::JSContextRef, msg: &str, exc: *mut sys::JSValueRef) {
    if exc.is_null() {
        return;
    }
    let s = JsString::new(msg);
    unsafe {
        let arg = sys::JSValueMakeString(ctx, s.as_raw());
        let e = sys::JSObjectMakeError(ctx, 1, &arg, ptr::null_mut());
        *exc = if e.is_null() { arg } else { e as sys::JSValueRef };
    }
}
