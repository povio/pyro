//! TextEncoder/TextDecoder, atob/btoa and BufferSource <-> bytes helpers.
//!
//! Typed-array access goes through the JSC C API directly. Every raw pointer
//! obtained from JSC is used immediately, before any call that could run JS
//! or allocate on the JS heap (which might move or detach the buffer).

use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use pyro_js::sys;
use pyro_js::{ClassDef, JsClass, JsError, JsResult, NoParent, Scope, Value};

use crate::util::*;

pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// Encodes `input` for a URL query or form submission, writing each character
/// `enc` cannot represent as `prefix`, its decimal code point, then `suffix`
/// (URL spec "percent-encode after encoding"; HTML's `&#NNN;` error mode).
pub(crate) fn encode_with_ncr(enc: &'static encoding_rs::Encoding, input: &str, prefix: &str, suffix: &str) -> Vec<u8> {
    let mut encoder = enc.new_encoder();
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        let needed = encoder.max_buffer_length_from_utf8_without_replacement(rest.len()).unwrap_or(rest.len() * 4 + 8);
        out.reserve(needed);
        let (result, read) = encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut out, true);
        rest = &rest[read..];
        match result {
            encoding_rs::EncoderResult::InputEmpty => return out,
            encoding_rs::EncoderResult::OutputFull => {}
            encoding_rs::EncoderResult::Unmappable(c) => {
                let _ = write!(out, "{prefix}{}{suffix}", c as u32);
            }
        }
    }
}

fn check_exc(s: &Scope<'_>, exc: sys::JSValueRef) -> JsResult<()> {
    if exc.is_null() {
        return Ok(());
    }
    // SAFETY: `exc` is a live exception value JSC just returned on this thread
    // for this context; wrapping it roots it for the scope's lifetime.
    let v = unsafe { Value::from_raw(s.ctx(), exc) };
    Err(JsError::thrown(pyro_js::Persistent::new(s, v)))
}

/// Copies the bytes viewed by an ArrayBuffer, TypedArray or DataView.
/// Returns `None` when `v` is not a BufferSource.
/// Rejects resizable `ArrayBuffer` and growable `SharedArrayBuffer` per WebIDL when `[AllowResizable]` is absent.
pub fn fixed_buffer_source_bytes(s: &Scope<'_>, v: Value<'_>) -> JsResult<Option<Vec<u8>>> {
    if v.is_object() && !encoding_helper(s, "checkFixedBufferSource")?.call(None, &[v])?.to_bool() {
        return Ok(None);
    }
    buffer_source_bytes(s, v)
}

/// Passes a zero-copy byte slice of an ArrayBuffer, TypedArray or DataView to `f`.
/// Returns `Ok(None)` when `v` is not a BufferSource.
///
/// `f` MUST NOT execute JS or allocate on the JS heap (which could move or detach the buffer).
pub fn with_buffer_source_bytes<R>(
    s: &Scope<'_>,
    v: Value<'_>,
    f: impl FnOnce(&[u8]) -> R,
) -> JsResult<Option<R>> {
    let Some(obj) = v.as_object() else { return Ok(None) };
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: `obj` is a live object rooted by the caller's stack frame.
    let ty = unsafe { sys::JSValueGetTypedArrayType(ctx, obj.as_raw() as sys::JSValueRef, &mut exc) };
    check_exc(s, exc)?;
    match ty {
        sys::kJSTypedArrayTypeArrayBuffer => {
            let mut exc = std::ptr::null();
            // SAFETY: obj is an ArrayBuffer; pointer/length are read and `f`
            // runs immediately before any further JS execution.
            unsafe {
                let len = sys::JSObjectGetArrayBufferByteLength(ctx, obj.as_raw(), &mut exc);
                check_exc(s, exc)?;
                if len == 0 {
                    return Ok(Some(f(&[])));
                }
                let ptr = sys::JSObjectGetArrayBufferBytesPtr(ctx, obj.as_raw(), &mut exc) as *const u8;
                check_exc(s, exc)?;
                if ptr.is_null() {
                    return Ok(Some(f(&[])));
                }
                Ok(Some(f(std::slice::from_raw_parts(ptr, len))))
            }
        }
        sys::kJSTypedArrayTypeNone => {
            // DataView and typed arrays without a JSC C API type (e.g. Float16Array)
            // expose their byte range through the realm's intrinsic view getters.
            let view = encoding_helper(s, "viewBytes")?.call(None, &[v])?;
            if view.is_null() {
                return Ok(None);
            }
            with_buffer_source_bytes(s, view, f)
        }
        _ => {
            let mut exc = std::ptr::null();
            // SAFETY: obj is a typed array; JSObjectGetTypedArrayBytesPtr
            // returns the backing store start; add the view byteOffset.
            // `f` runs immediately before any further JS execution.
            unsafe {
                let len = sys::JSObjectGetTypedArrayByteLength(ctx, obj.as_raw(), &mut exc);
                check_exc(s, exc)?;
                if len == 0 {
                    return Ok(Some(f(&[])));
                }
                let offset = sys::JSObjectGetTypedArrayByteOffset(ctx, obj.as_raw(), &mut exc);
                check_exc(s, exc)?;
                let ptr = sys::JSObjectGetTypedArrayBytesPtr(ctx, obj.as_raw(), &mut exc) as *const u8;
                check_exc(s, exc)?;
                if ptr.is_null() {
                    return Ok(Some(f(&[])));
                }
                Ok(Some(f(std::slice::from_raw_parts(ptr.add(offset), len))))
            }
        }
    }
}

/// Type-erased [`with_buffer_source_bytes`] for [`pyro_webapi_crypto::BufferHost`].
pub fn with_buffer_source_bytes_dyn(
    s: &Scope<'_>,
    v: Value<'_>,
    f: &mut dyn FnMut(&[u8]),
) -> JsResult<bool> {
    Ok(with_buffer_source_bytes(s, v, f)?.is_some())
}

/// Copies the bytes viewed by an ArrayBuffer, TypedArray or DataView.
/// Returns `None` when `v` is not a BufferSource.
pub fn buffer_source_bytes(s: &Scope<'_>, v: Value<'_>) -> JsResult<Option<Vec<u8>>> {
    with_buffer_source_bytes(s, v, |bytes| bytes.to_vec())
}

/// Buffer conversions use the realm's original typed-array and DataView intrinsics.
pub(crate) fn install(s: &Scope<'_>, helpers: Value<'_>) -> JsResult<()> {
    s.keep_value("encoding_helpers", helpers);
    if let Some(obj) = helpers.as_object() {
        if let Ok(v) = obj.get_atom("decodeFastCheck") {
            s.keep_value("enc_decodeFastCheck", v);
        }
        if let Ok(v) = obj.get_atom("encodeIntoCapacity") {
            s.keep_value("enc_encodeIntoCapacity", v);
        }
    }
    crate::target::page_of(s)?.encoding_helpers.borrow_mut().insert(s.realm_id(), pyro_js::Persistent::new(s, helpers));
    Ok(())
}

pub(crate) fn encoding_helper<'s>(s: &Scope<'s>, name: &'static str) -> JsResult<pyro_js::Object<'s>> {
    if name == "decodeFastCheck" {
        if let Some(f) = s.kept_value("enc_decodeFastCheck").and_then(|v| v.as_object()) {
            return Ok(f);
        }
    } else if name == "encodeIntoCapacity" {
        if let Some(f) = s.kept_value("enc_encodeIntoCapacity").and_then(|v| v.as_object()) {
            return Ok(f);
        }
    }
    if let Some(helpers) = s.kept_value("encoding_helpers").and_then(|v| v.as_object()) {
        return Ok(helpers.get_atom(name)?.as_object().expect("encoding function"));
    }
    let page = crate::target::page_of(s)?;
    let map = page.encoding_helpers.borrow();
    let helpers = map.get(&s.realm_id())
        .ok_or_else(|| JsError::Type("Encoding bindings are not installed".into()))?;
    Ok(helpers.get(s).as_object().expect("encoding helpers").get_atom(name)?.as_object().expect("encoding function"))
}

/// Frees a `Box<[u8]>` handed to JSC by [`uint8_array_boxed`]: `bytes` is the
/// slice pointer and `context` is the slice length.
unsafe extern "C" fn free_boxed_slice(bytes: *mut std::ffi::c_void, context: *mut std::ffi::c_void) {
    // SAFETY: `bytes` and `context` were produced by `Box::into_raw` on a `Box<[u8]>`, freed once by JSC.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(bytes as *mut u8, context as usize)) });
}

/// New `Uint8Array` taking ownership of a `Box<[u8]>` with a single allocation
/// (no extra copy and no double-boxing).
fn uint8_array_boxed<'s>(s: &Scope<'s>, owned: Box<[u8]>) -> JsResult<Value<'s>> {
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: the boxed slice lives until JSC frees the buffer (`free_boxed_slice`); an empty array
    // is made by JSC itself (nothing to copy).
    unsafe {
        let len = owned.len();
        if len == 0 {
            let obj = sys::JSObjectMakeTypedArray(ctx, sys::kJSTypedArrayTypeUint8Array, 0, &mut exc);
            check_exc(s, exc)?;
            return Ok(Value::from_raw(ctx, obj as sys::JSValueRef));
        }
        let data = Box::into_raw(owned) as *mut u8;
        let obj = sys::JSObjectMakeTypedArrayWithBytesNoCopy(
            ctx,
            sys::kJSTypedArrayTypeUint8Array,
            data as *mut std::ffi::c_void,
            len,
            Some(free_boxed_slice),
            len as *mut std::ffi::c_void,
            &mut exc,
        );
        if obj.is_null() || !exc.is_null() {
            // JSC wrapped the memory in its ArrayBuffer before making the view, so the buffer's release
            // has run (or will run) `free_boxed_slice`: freeing here as well would be a double free.
            check_exc(s, exc)?;
            return Err(JsError::Type("Failed to allocate a Uint8Array".into()));
        }
        Ok(Value::from_raw(ctx, obj as sys::JSValueRef))
    }
}

/// New `Uint8Array` holding a copy of `bytes`. Its buffer is JSC's own `ArrayBuffer` over memory this
/// side owns: reading the bytes of a buffer through `JSObjectGetTypedArrayBytesPtr` pins and locks
/// it, and a locked buffer cannot be transferred (`postMessage(ab, [ab.buffer])` would leave it
/// attached), so a fresh buffer is never touched through that call.
pub fn uint8_array<'s>(s: &Scope<'s>, bytes: &[u8]) -> JsResult<Value<'s>> {
    if bytes.is_empty() {
        return uint8_array_boxed(s, Box::new([]));
    }
    uint8_array_boxed(s, bytes.into())
}

/// New `Uint8Array` taking ownership of `bytes` without copying when `len == capacity`.
pub(crate) fn uint8_array_owned<'s>(s: &Scope<'s>, bytes: Vec<u8>) -> JsResult<Value<'s>> {
    uint8_array_boxed(s, bytes.into_boxed_slice())
}

/// New `ArrayBuffer` taking ownership of a `Box<[u8]>` directly via
/// `JSObjectMakeArrayBufferWithBytesNoCopy` (no throwaway `Uint8Array` or `.buffer` lookup).
fn array_buffer_boxed<'s>(s: &Scope<'s>, owned: Box<[u8]>) -> JsResult<Value<'s>> {
    let len = owned.len();
    if len == 0 {
        let arr = uint8_array_boxed(s, Box::new([]))?;
        return arr.as_object().expect("typed array").get_atom("buffer");
    }
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: `owned` stays alive until JSC runs `free_boxed_slice` on buffer finalization.
    unsafe {
        let data = Box::into_raw(owned) as *mut u8;
        let obj = sys::JSObjectMakeArrayBufferWithBytesNoCopy(
            ctx,
            data as *mut std::ffi::c_void,
            len,
            Some(free_boxed_slice),
            len as *mut std::ffi::c_void,
            &mut exc,
        );
        if obj.is_null() || !exc.is_null() {
            check_exc(s, exc)?;
            return Err(JsError::Type("Failed to allocate an ArrayBuffer".into()));
        }
        Ok(Value::from_raw(ctx, obj as sys::JSValueRef))
    }
}

/// New `ArrayBuffer` holding a copy of `bytes`.
pub fn array_buffer<'s>(s: &Scope<'s>, bytes: &[u8]) -> JsResult<Value<'s>> {
    if bytes.is_empty() {
        return array_buffer_boxed(s, Box::new([]));
    }
    array_buffer_boxed(s, bytes.into())
}

/// New `ArrayBuffer` taking ownership of `bytes` without copying when `len == capacity`.
pub(crate) fn array_buffer_owned<'s>(s: &Scope<'s>, bytes: Vec<u8>) -> JsResult<Value<'s>> {
    array_buffer_boxed(s, bytes.into_boxed_slice())
}

pub struct TextEncoder;
impl JsClass for TextEncoder {
    const NAME: &'static str = "TextEncoder";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, _a| s.wrap_new::<TextEncoder>((), nt, None));
        def.getter("encoding", |s, _d| Ok(s.string("utf-8")));
        def.pure_method("encode", 0, |s, _d, a| {
            let arg = a.get(0);
            if arg.is_undefined() {
                return uint8_array(s, &[]);
            }
            match str_of(&arg)? {
                std::borrow::Cow::Borrowed(text) => uint8_array(s, text.as_bytes()),
                std::borrow::Cow::Owned(text) => uint8_array_boxed(s, text.into_bytes().into_boxed_slice()),
            }
        });
        def.method("encodeInto", 2, |s, _d, a| {
            a.require(2, "TextEncoder.encodeInto")?;
            let arg0 = a.get(0);
            let value = a.get(1);
            let write_text = |text: &str, cap: usize| -> JsResult<Value<'_>> {
                let dest = value.as_object().expect("validated Uint8Array");
                // Largest prefix of whole code points that fits.
                let (end, read16) = if text.is_ascii() {
                    let n = text.len().min(cap);
                    (n, n)
                } else {
                    let mut end = 0;
                    let mut read16 = 0;
                    for (i, c) in text.char_indices() {
                        if i + c.len_utf8() > cap {
                            break;
                        }
                        end = i + c.len_utf8();
                        read16 += c.len_utf16();
                    }
                    (end, read16)
                };
                if end > 0 {
                    let ctx = s.ctx();
                    let mut exc = std::ptr::null();
                    // SAFETY: `dest` was validated as a fixed-length Uint8Array above; we copy
                    // immediately before any further JS execution or allocation.
                    let written_direct = unsafe {
                        let ty = sys::JSValueGetTypedArrayType(ctx, dest.as_raw() as sys::JSValueRef, &mut exc);
                        check_exc(s, exc)?;
                        if ty == sys::kJSTypedArrayTypeUint8Array {
                            let len = sys::JSObjectGetTypedArrayByteLength(ctx, dest.as_raw(), &mut exc);
                            check_exc(s, exc)?;
                            let offset = sys::JSObjectGetTypedArrayByteOffset(ctx, dest.as_raw(), &mut exc);
                            check_exc(s, exc)?;
                            let ptr = sys::JSObjectGetTypedArrayBytesPtr(ctx, dest.as_raw(), &mut exc) as *mut u8;
                            check_exc(s, exc)?;
                            if !ptr.is_null() && end <= len {
                                std::ptr::copy_nonoverlapping(text.as_bytes().as_ptr(), ptr.add(offset), end);
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if !written_direct {
                        for (i, b) in text.as_bytes()[..end].iter().enumerate() {
                            dest.set_index(i as u32, s.number(*b as f64))?;
                        }
                    }
                }
                let r = s.object();
                r.set_atom("read", s.number(read16 as f64))?;
                r.set_atom("written", s.number(end as f64))?;
                Ok(r.value())
            };
            // Fast path: arg0 is already a JS string (no toString() side effect possible),
            // so validate destination first then borrow the string zero-copy via `with_str`.
            if arg0.is_string() {
                let cap = encoding_helper(s, "encodeIntoCapacity")?.call(None, &[value])?.to_number()? as usize;
                return with_str(arg0, |text| write_text(text, cap));
            }
            let text = str_of(&arg0)?;
            let cap = encoding_helper(s, "encodeIntoCapacity")?.call(None, &[value])?.to_number()? as usize;
            write_text(&text, cap)
        });
    }
}

#[derive(Default)]
struct DecoderState {
    /// Held between `decode(..., {stream: true})` calls; None starts afresh.
    decoder: Option<encoding_rs::Decoder>,
    /// Unconsumed bytes (e.g. an ASCII byte restored to the I/O queue) after a fatal streaming error.
    pending: Vec<u8>,
}

pub struct DecoderData {
    encoding: &'static encoding_rs::Encoding,
    fatal: bool,
    ignore_bom: bool,
    state: std::cell::RefCell<DecoderState>,
}

pub struct TextDecoder;
impl JsClass for TextDecoder {
    const NAME: &'static str = "TextDecoder";
    type Data = DecoderData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, a| {
            let label = if a.get(0).is_undefined() { "utf-8".to_owned() } else { dom_string(a.get(0))? };
            let encoding = encoding_rs::Encoding::for_label_no_replacement(label.as_bytes())
                .ok_or_else(|| JsError::Range(format!("The encoding label provided ('{label}') is invalid.").into()))?;
            let (fatal, ignore_bom) = match a.get(1).as_object() {
                Some(o) => (o.get_atom("fatal")?.to_bool(), o.get_atom("ignoreBOM")?.to_bool()),
                None => (false, false),
            };
            s.wrap_new::<TextDecoder>(
                DecoderData { encoding, fatal, ignore_bom, state: Default::default() },
                nt,
                None,
            )
        });
        def.getter("encoding", |s, d| Ok(s.string(&d.encoding.name().to_ascii_lowercase())));
        def.getter("fatal", |s, d| Ok(s.boolean(d.fatal)));
        def.getter("ignoreBOM", |s, d| Ok(s.boolean(d.ignore_bom)));
        def.method("decode", 0, |s, d, a| {
            let input = a.get(0);
            let options = a.get(1);
            // Fast path: non-shared fixed-length BufferSource without an options dictionary
            // (no `stream` getter can run to mutate or detach the input).
            let (last, direct_input, private) = if !input.is_undefined() && options.as_object().is_none() {
                if encoding_helper(s, "decodeFastCheck")?.call(None, &[input])?.to_bool() {
                    (true, Some(input), None)
                } else {
                    let view = encoding_helper(s, "fixedByteView")?.call(None, &[input, s.boolean(true)])?;
                    let private = encoding_helper(s, "privateDecoderView")?.call(None, &[view])?;
                    (true, None, Some(private))
                }
            } else {
                // Web IDL converts the BufferSource before the options dictionary.
                // Keep the view live until the stream getter has finished: it can
                // change the bytes or detach the input before decoding starts.
                let view = if input.is_undefined() {
                    None
                } else {
                    Some(encoding_helper(s, "fixedByteView")?.call(None, &[input, s.boolean(true)])?)
                };
                let last = match options.as_object() {
                    Some(o) => !o.get_atom("stream")?.to_bool(),
                    None => true,
                };
                let private = match view {
                    Some(view) => Some(encoding_helper(s, "privateDecoderView")?.call(None, &[view])?),
                    None => None,
                };
                (last, None, private)
            };
            enum Decoded {
                Stack([u8; 512], usize),
                Heap(String),
            }
            let decode_slice = |bytes: &[u8]| -> JsResult<Decoded> {
                let mut state = d.state.borrow_mut();
                // Fast path: stateless final UTF-8 decode of pure ASCII bytes needs
                // no `encoding_rs::Decoder` and (for <= 512 B) no heap allocation.
                if last
                    && d.encoding == encoding_rs::UTF_8
                    && state.decoder.is_none()
                    && state.pending.is_empty()
                    && bytes.is_ascii()
                {
                    if bytes.len() <= 512 {
                        let mut buf = [0u8; 512];
                        buf[..bytes.len()].copy_from_slice(bytes);
                        return Ok(Decoded::Stack(buf, bytes.len()));
                    }
                    // SAFETY: ASCII bytes are valid UTF-8.
                    return Ok(Decoded::Heap(unsafe { String::from_utf8_unchecked(bytes.to_vec()) }));
                }
                let mut combined;
                let input: &[u8] = if state.pending.is_empty() {
                    bytes
                } else {
                    combined = std::mem::take(&mut state.pending);
                    combined.extend_from_slice(bytes);
                    &combined
                };
                let decoder = state.decoder.get_or_insert_with(|| {
                    if d.ignore_bom {
                        d.encoding.new_decoder_without_bom_handling()
                    } else {
                        // Only the encoding's own BOM is dropped; it never switches encoding.
                        d.encoding.new_decoder_with_bom_removal()
                    }
                });
                let capacity = decoder.max_utf8_buffer_length(input.len()).unwrap_or(input.len());
                let mut text = String::with_capacity(capacity);
                let malformed = if d.fatal {
                    let (result, read) = decoder.decode_to_string_without_replacement(input, &mut text, last);
                    if matches!(result, encoding_rs::DecoderResult::Malformed(..)) {
                        if !last && read < input.len() && input[read] < 0x80 {
                            state.pending.push(input[read]);
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    let _ = decoder.decode_to_string(input, &mut text, last);
                    false
                };
                // A streaming error can leave the decoder in a valid shifted state
                // (such as ISO-2022-JP Roman). A final call starts the next stream afresh.
                if last {
                    state.decoder = None;
                    state.pending.clear();
                }
                if malformed {
                    return Err(JsError::Type("The encoded data was not valid.".into()));
                }
                Ok(Decoded::Heap(text))
            };
            let decoded = match (direct_input, private) {
                (Some(src), _) => with_buffer_source_bytes(s, src, decode_slice)?
                    .ok_or_else(|| JsError::Type("Expected a BufferSource".into()))??,
                (None, Some(private)) => with_buffer_source_bytes(s, private, decode_slice)?
                    .expect("privateDecoderView returns a Uint8Array")?,
                (None, None) => decode_slice(&[])?,
            };
            match decoded {
                Decoded::Stack(buf, len) => {
                    // SAFETY: ASCII bytes are valid UTF-8.
                    Ok(s.string(unsafe { std::str::from_utf8_unchecked(&buf[..len]) }))
                }
                Decoded::Heap(text) => Ok(s.string(&text)),
            }
        });
    }
}

/// `btoa(data)`: Latin-1 string -> base64.
pub fn btoa(input: &str) -> JsResult<String> {
    if input.is_ascii() {
        return Ok(base64::engine::general_purpose::STANDARD.encode(input.as_bytes()));
    }
    let mut bytes = Vec::with_capacity(input.len());
    for c in input.chars() {
        let cp = c as u32;
        if cp > 0xFF {
            return Err(JsError::dom(
                "InvalidCharacterError",
                "The string to be encoded contains characters outside of the Latin1 range.",
            ));
        }
        bytes.push(cp as u8);
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

const ATOB_ENGINE: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    base64::engine::GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone),
);

std::thread_local! {
    static B64_STR_SCRATCH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    static B64_BYTES_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Zero-alloc JS `btoa(arg)` using `with_str` + thread-local scratch buffer.
pub(crate) fn btoa_js<'s>(s: &Scope<'s>, arg: Value<'s>) -> JsResult<Value<'s>> {
    with_str(arg, |input| {
        B64_STR_SCRATCH.with(|cell| {
            let mut out = cell.borrow_mut();
            out.clear();
            if input.is_ascii() {
                base64::engine::general_purpose::STANDARD.encode_string(input.as_bytes(), &mut out);
                return Ok(s.string(&out));
            }
            B64_BYTES_SCRATCH.with(|bcell| {
                let mut bytes = bcell.borrow_mut();
                bytes.clear();
                bytes.reserve(input.len());
                for c in input.chars() {
                    let cp = c as u32;
                    if cp > 0xFF {
                        return Err(JsError::dom(
                            "InvalidCharacterError",
                            "The string to be encoded contains characters outside of the Latin1 range.",
                        ));
                    }
                    bytes.push(cp as u8);
                }
                base64::engine::general_purpose::STANDARD.encode_string(&*bytes, &mut out);
                Ok(s.string(&out))
            })
        })
    })
}

/// Zero-alloc JS `atob(arg)` using `with_str` + thread-local scratch buffers.
pub(crate) fn atob_js<'s>(s: &Scope<'s>, arg: Value<'s>) -> JsResult<Value<'s>> {
    with_str(arg, |input| {
        B64_BYTES_SCRATCH.with(|bcell| {
            let mut decoded = bcell.borrow_mut();
            decoded.clear();
            let owned_cleaned;
            let mut cleaned: &[u8] = if input.as_bytes().iter().any(u8::is_ascii_whitespace) {
                owned_cleaned = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect::<Vec<u8>>();
                &owned_cleaned
            } else {
                input.as_bytes()
            };
            if cleaned.len().is_multiple_of(4) {
                if cleaned.ends_with(b"==") {
                    cleaned = &cleaned[..cleaned.len() - 2];
                } else if cleaned.ends_with(b"=") {
                    cleaned = &cleaned[..cleaned.len() - 1];
                }
            }
            if cleaned.len() % 4 == 1 {
                return Err(JsError::dom("InvalidCharacterError", "The string to be decoded is not correctly encoded."));
            }
            ATOB_ENGINE
                .decode_vec(cleaned, &mut decoded)
                .map_err(|_| JsError::dom("InvalidCharacterError", "The string to be decoded is not correctly encoded."))?;
            if decoded.is_ascii() {
                // SAFETY: ASCII bytes are valid UTF-8.
                return Ok(s.string(unsafe { std::str::from_utf8_unchecked(&decoded) }));
            }
            B64_STR_SCRATCH.with(|scell| {
                let mut out = scell.borrow_mut();
                out.clear();
                out.reserve(decoded.len());
                for &b in decoded.iter() {
                    out.push(b as char);
                }
                Ok(s.string(&out))
            })
        })
    })
}

/// `atob(data)`: forgiving-base64 decode -> Latin-1 string.
pub fn atob(input: &str) -> JsResult<String> {
    let owned_cleaned;
    let mut cleaned: &[u8] = if input.as_bytes().iter().any(u8::is_ascii_whitespace) {
        owned_cleaned = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect::<Vec<u8>>();
        &owned_cleaned
    } else {
        input.as_bytes()
    };
    // At most two `=` of padding, and only to a multiple of four.
    if cleaned.len().is_multiple_of(4) {
        if cleaned.ends_with(b"==") {
            cleaned = &cleaned[..cleaned.len() - 2];
        } else if cleaned.ends_with(b"=") {
            cleaned = &cleaned[..cleaned.len() - 1];
        }
    }
    if cleaned.len() % 4 == 1 {
        return Err(JsError::dom("InvalidCharacterError", "The string to be decoded is not correctly encoded."));
    }
    // Leftover bits of the last character are discarded, not an error.
    // `RequireNone` rejects any remaining `=` and all non-base64 bytes in a single pass.
    let bytes = ATOB_ENGINE
        .decode(cleaned)
        .map_err(|_| JsError::dom("InvalidCharacterError", "The string to be decoded is not correctly encoded."))?;
    if bytes.is_ascii() {
        // SAFETY: ASCII bytes are valid UTF-8.
        return Ok(unsafe { String::from_utf8_unchecked(bytes) });
    }
    Ok(bytes.into_iter().map(|b| b as char).collect())
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<TextEncoder>();
    engine.register::<TextDecoder>();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_roundtrip() {
        assert_eq!(btoa("hello").unwrap(), "aGVsbG8=");
        assert_eq!(atob("aGVsbG8=").unwrap(), "hello");
        assert_eq!(atob(" aGVs bG8 ").unwrap(), "hello");
        assert!(atob("a").is_err());
        // Forgiving-base64: unpadded input, leftover bits, at most two `=`.
        assert_eq!(atob("YR").unwrap(), "a");
        assert_eq!(atob("ab").unwrap(), "i");
        assert_eq!(atob("ab\t=\n=").unwrap(), "i");
        assert!(atob("====").is_err());
        assert!(atob("abc=====").is_err());
        assert!(atob("abcd====").is_err());
        assert!(btoa("ž").is_err());
        assert_eq!(atob(&btoa("\u{ff}\u{0}").unwrap()).unwrap(), "\u{ff}\u{0}");
    }
}
