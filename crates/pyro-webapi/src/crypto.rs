//! Web Crypto: `crypto.getRandomValues`, `crypto.randomUUID`,
//! `crypto.subtle.digest` (SHA-1/256/384/512, native; the Keccak digests go
//! through subtle.js like the other SubtleCrypto operations) and the other
//! SubtleCrypto operations with `CryptoKey`, which run in subtle.js over the
//! primitives of crypto_subtle.rs. That script is made on a realm's first
//! SubtleCrypto call other than `digest` or its first read of `CryptoKey`, so
//! realms that never use keys pay one global accessor.
//!
//! `getRandomValues` writes into the caller's typed array through the JSC C
//! API (backing store pointer + byteOffset); the pointer is obtained and
//! used with no intervening JS call.

use pyro_js::sys;
use std::rc::Rc;

use pyro_js::{Args, ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Persistent, Scope, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::page::PageDom;
use crate::util::*;
use crate::window::WindowHost;

/// QuotaExceededError limit of `getRandomValues` (Web Crypto §10.1.1).
const MAX_RANDOM_BYTES: usize = 65536;

fn check_exc(s: &Scope<'_>, exc: sys::JSValueRef) -> JsResult<()> {
    if exc.is_null() {
        return Ok(());
    }
    // SAFETY: `exc` is the live exception JSC just returned for this context.
    let v = unsafe { Value::from_raw(s.ctx(), exc) };
    Err(JsError::thrown(pyro_js::Persistent::new(s, v)))
}

fn fill_random(buf: &mut [u8]) -> JsResult<()> {
    getrandom::fill(buf).map_err(|e| JsError::dom("OperationError", format!("random source failed: {e}")))
}

/// A random 64-bit value from the OS generator (salts that must differ between frames and not be guessable).
pub fn random_u64() -> u64 {
    getrandom::u64().expect("the OS random number generator failed")
}

/// `crypto.getRandomValues(array)`: integer typed arrays only.
fn get_random_values<'s>(s: &Scope<'s>, v: Value<'s>) -> JsResult<Value<'s>> {
    let obj = v.as_object().ok_or_else(|| {
        JsError::Type(
            "Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.".into(),
        )
    })?;
    let ctx = s.ctx();
    let mut exc = std::ptr::null();
    // SAFETY: `obj` is rooted by the caller's argument frame.
    let ty = unsafe { sys::JSValueGetTypedArrayType(ctx, obj.as_raw() as sys::JSValueRef, &mut exc) };
    check_exc(s, exc)?;
    let integer = matches!(
        ty,
        sys::kJSTypedArrayTypeInt8Array
            | sys::kJSTypedArrayTypeUint8Array
            | sys::kJSTypedArrayTypeUint8ClampedArray
            | sys::kJSTypedArrayTypeInt16Array
            | sys::kJSTypedArrayTypeUint16Array
            | sys::kJSTypedArrayTypeInt32Array
            | sys::kJSTypedArrayTypeUint32Array
            | sys::kJSTypedArrayTypeBigInt64Array
            | sys::kJSTypedArrayTypeBigUint64Array
    );
    if !integer {
        return Err(JsError::dom("TypeMismatchError", "The provided ArrayBufferView is not an integer-typed array."));
    }
    let mut exc = std::ptr::null();
    // SAFETY: integer typed array confirmed above; length then pointer are
    // read and the bytes filled before returning control to JS.
    let len = unsafe { sys::JSObjectGetTypedArrayByteLength(ctx, obj.as_raw(), &mut exc) };
    check_exc(s, exc)?;
    if len > MAX_RANDOM_BYTES {
        return Err(JsError::dom(
            "QuotaExceededError",
            format!("The ArrayBufferView's byte length ({len}) exceeds the number of bytes of entropy available via this API ({MAX_RANDOM_BYTES})."),
        ));
    }
    if len == 0 {
        return Ok(v);
    }
    let mut exc = std::ptr::null();
    // SAFETY: as above. JSObjectGetTypedArrayBytesPtr returns the start of the
    // backing store, so the view's byteOffset is added; the view spans `len`
    // bytes from there. No JS runs between obtaining the pointer and writing.
    unsafe {
        let offset = sys::JSObjectGetTypedArrayByteOffset(ctx, obj.as_raw(), &mut exc);
        check_exc(s, exc)?;
        let ptr = sys::JSObjectGetTypedArrayBytesPtr(ctx, obj.as_raw(), &mut exc) as *mut u8;
        check_exc(s, exc)?;
        if !ptr.is_null() {
            fill_random(std::slice::from_raw_parts_mut(ptr.add(offset), len))?;
        }
    }
    Ok(v)
}

#[inline]
fn format_uuid(b: &[u8; 16], out: &mut [u8; 36]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut o = 0usize;
    for (i, &byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out[o] = b'-';
            o += 1;
        }
        out[o] = HEX[(byte >> 4) as usize];
        out[o + 1] = HEX[(byte & 0x0f) as usize];
        o += 2;
    }
}

fn random_uuid_bytes() -> JsResult<[u8; 36]> {
    let mut b = [0u8; 16];
    fill_random(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let mut out = [0u8; 36];
    format_uuid(&b, &mut out);
    Ok(out)
}

/// RFC 4122 version 4 UUID string.
pub(crate) fn random_uuid() -> JsResult<String> {
    let out = random_uuid_bytes()?;
    // SAFETY: `format_uuid` writes only ASCII hex digits and '-'.
    Ok(unsafe { std::str::from_utf8_unchecked(&out) }.to_owned())
}

pub struct Crypto;
impl JsClass for Crypto {
    const NAME: &'static str = "Crypto";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.method("getRandomValues", 1, |s, _d, a| {
            a.require(1, "Crypto.getRandomValues")?;
            get_random_values(s, a.get(0))
        });
        def.method("randomUUID", 0, |s, _d, _a| {
            let out = random_uuid_bytes()?;
            // SAFETY: `format_uuid` writes only ASCII hex digits and '-'.
            Ok(s.string(unsafe { std::str::from_utf8_unchecked(&out) }))
        });
        def.getter("subtle", |s, _d| {
            let key = IdentityKey(1 << 55, 2);
            let page = crate::target::page_of(s)?;
            // `[SecureContext] readonly attribute SubtleCrypto subtle`: nothing in an insecure one.
            if !secure_realm(s, &page) {
                return Ok(s.undefined());
            }
            crate::window::same_object(s, &page, key, || s.wrap::<SubtleCrypto>((), Some(key)))
        });
    }
}

/// Whether the realm (a window or a worker) is a secure context.
fn secure_realm(s: &Scope<'_>, page: &Rc<PageDom>) -> bool {
    crate::worker_scope::secure_worker(s).unwrap_or_else(|| crate::secure_context::secure(s, page))
}

/// Whether `v` is a SharedArrayBuffer or a view onto one (a BufferSource that is not `[AllowShared]`).
const SHARED_CHECK: &str = r"(() => {
  'use strict';
  const apply = Reflect.apply;
  const typedProto = Object.getPrototypeOf(Uint8Array.prototype);
  const viewBuffer = Object.getOwnPropertyDescriptor(typedProto, 'buffer').get;
  const dataViewBuffer = Object.getOwnPropertyDescriptor(DataView.prototype, 'buffer').get;
  const byteLength = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
  const isArrayBuffer = (b) => { try { apply(byteLength, b, []); return true; } catch (_) { return false; } };
  return (v) => {
    let buffer = v;
    try { buffer = apply(viewBuffer, v, []); } catch (_) {
      try { buffer = apply(dataViewBuffer, v, []); } catch (_) { /* not a view: `v` is the buffer */ }
    }
    return !isArrayBuffer(buffer);
  };
})()";

fn is_shared_buffer(s: &Scope<'_>, v: Value<'_>) -> JsResult<bool> {
    let check = s.agent_value("crypto.shared", SHARED_CHECK)?.as_object().ok_or_else(unavailable)?;
    Ok(check.call(None, &[v])?.to_bool())
}

#[derive(Clone, Copy)]
enum DigestAlg {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

fn parse_digest_alg(s: &str) -> Option<DigestAlg> {
    if s.eq_ignore_ascii_case("SHA-256") {
        Some(DigestAlg::Sha256)
    } else if s.eq_ignore_ascii_case("SHA-1") {
        Some(DigestAlg::Sha1)
    } else if s.eq_ignore_ascii_case("SHA-384") {
        Some(DigestAlg::Sha384)
    } else if s.eq_ignore_ascii_case("SHA-512") {
        Some(DigestAlg::Sha512)
    } else {
        None
    }
}

fn digest_alg(v: Value<'_>) -> JsResult<Option<DigestAlg>> {
    let name = match v.as_object() {
        Some(o) if !v.is_string() => o.get_atom("name")?,
        _ => v,
    };
    if name.is_undefined() {
        return Err(JsError::Type("Algorithm: name is required".into()));
    }
    if name.is_string() {
        return crate::util::with_str(name, |s| Ok(parse_digest_alg(s)));
    }
    let s = dom_string(name)?;
    Ok(parse_digest_alg(&s))
}

fn is_shared_buffer_fast(s: &Scope<'_>, v: Value<'_>) -> JsResult<bool> {
    let Some(obj) = v.as_object() else {
        return Ok(false);
    };
    if let Some(ab_proto) = s.kept_value("enc_abProto") {
        let ctx = s.ctx();
        let mut exc = std::ptr::null();
        // SAFETY: `obj` is a live object rooted by the caller's argument frame.
        let ty = unsafe { sys::JSValueGetTypedArrayType(ctx, obj.as_raw() as sys::JSValueRef, &mut exc) };
        check_exc(s, exc)?;
        if ty == sys::kJSTypedArrayTypeArrayBuffer {
            // SAFETY: `obj` was just verified to be an ArrayBuffer.
            let proto = unsafe { sys::JSObjectGetPrototype(ctx, obj.as_raw()) };
            if proto == ab_proto.as_raw() {
                return Ok(false);
            }
        } else if ty != sys::kJSTypedArrayTypeNone {
            // SAFETY: `obj` was just verified to be a TypedArray.
            let buf_raw = unsafe { sys::JSObjectGetTypedArrayBuffer(ctx, obj.as_raw(), &mut exc) };
            check_exc(s, exc)?;
            let proto = unsafe { sys::JSObjectGetPrototype(ctx, buf_raw) };
            if proto == ab_proto.as_raw() {
                return Ok(false);
            }
        }
    }
    is_shared_buffer(s, v)
}

fn rejected<'s>(s: &Scope<'s>, error: JsError) -> JsResult<Value<'s>> {
    let d = s.deferred()?;
    d.reject(s, error.to_value(s))?;
    Ok(d.promise.get(s))
}

pub struct SubtleCrypto;
impl JsClass for SubtleCrypto {
    const NAME: &'static str = "SubtleCrypto";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.static_method("supports", 2, |s, a| {
            a.require(2, "SubtleCrypto.supports")?;
            let page = crate::target::page_of(s)?;
            let module = subtle_module(s, &page)?;
            let args: Vec<_> = a.iter().collect();
            module.get_atom("supports")?.as_object().ok_or_else(unavailable)?.call(None, &args)
        });
        // Promise-returning operations: a foreign receiver rejects ("Illegal invocation") rather than throws.
        def.promise_method("digest", 2, |s, _d, a| {
            // Argument errors reject the promise (Web Crypto §14.3.5).
            let result = (|| -> JsResult<Option<([u8; 64], usize)>> {
                a.require(2, "SubtleCrypto.digest")?;
                let Some(alg) = digest_alg(a.get(0))? else {
                    return Ok(None);
                };
                if is_shared_buffer_fast(s, a.get(1))? {
                    return Err(JsError::Type("Failed to execute 'digest' on 'SubtleCrypto': parameter 2 must not be a shared buffer.".into()));
                }
                let hashed = crate::encoding::with_buffer_source_bytes(s, a.get(1), |data| {
                    let mut out = [0u8; 64];
                    let len = match alg {
                        DigestAlg::Sha1 => {
                            let d = Sha1::digest(data);
                            out[..d.len()].copy_from_slice(&d);
                            d.len()
                        }
                        DigestAlg::Sha256 => {
                            let d = Sha256::digest(data);
                            out[..d.len()].copy_from_slice(&d);
                            d.len()
                        }
                        DigestAlg::Sha384 => {
                            let d = Sha384::digest(data);
                            out[..d.len()].copy_from_slice(&d);
                            d.len()
                        }
                        DigestAlg::Sha512 => {
                            let d = Sha512::digest(data);
                            out[..d.len()].copy_from_slice(&d);
                            d.len()
                        }
                    };
                    (out, len)
                })?
                .ok_or_else(|| {
                    JsError::Type("Failed to execute 'digest' on 'SubtleCrypto': parameter 2 is not of type '(ArrayBuffer or ArrayBufferView)'.".into())
                })?;
                Ok(Some(hashed))
            })();
            match result {
                Ok(None) => subtle_call(s, "digest", a),
                Ok(Some((bytes, len))) => {
                    let d = s.deferred()?;
                    let ab = crate::encoding::array_buffer(s, &bytes[..len])?;
                    d.resolve(s, ab)?;
                    Ok(d.promise.get(s))
                }
                Err(JsError::Terminated) => Err(JsError::Terminated),
                Err(e) => rejected(s, e),
            }
        });
        macro_rules! operations {
            ($($m:literal: $length:literal),*) => {$(
                def.promise_method($m, $length, |s, _d, a| subtle_call(s, $m, a));
            )*};
        }
        def.promise_method("getPublicKey", 2, |s, _d, a| subtle_call(s, "getPublicKey", a));
        operations!(
            "encrypt": 3,
            "decrypt": 3,
            "sign": 3,
            "verify": 4,
            "generateKey": 3,
            "deriveKey": 5,
            "deriveBits": 2,
            "importKey": 5,
            "exportKey": 2,
            "wrapKey": 4,
            "unwrapKey": 7,
            "encapsulateKey": 5,
            "encapsulateBits": 2,
            "decapsulateKey": 6,
            "decapsulateBits": 3
        );
    }
}

/// Kept on the realm's `navigator` (a hidden property), itself kept per realm.
const SUBTLE_KEY: &str = "lpSubtle";

fn unavailable() -> JsError {
    JsError::Type("Web Crypto is unavailable in this realm".into())
}

/// This realm's subtle.js module, made on first use.
fn subtle_module<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Object<'s>> {
    let holder = crate::worker_scope::module_holder(s, page)?;
    if let Some(module) = s.get_hidden(holder, SUBTLE_KEY)?.and_then(|v| v.as_object()) {
        return Ok(module);
    }
    let natives = Persistent::new(s, crate::crypto_subtle::natives(s)?.value());
    let factory = s.eval(include_str!("subtle.js"), Some("pyro://internal/subtle.js"), 1)?;
    let module = factory
        .as_object()
        .ok_or_else(unavailable)?
        .call(None, &[natives.get(s), crate::lazy_module::intrinsics(s)])?;
    s.set_hidden(holder, SUBTLE_KEY, module)?;
    module.as_object().ok_or_else(unavailable)
}

/// `crypto.subtle.<name>(...)`: a promise; argument errors reject it.
fn subtle_call<'s>(s: &Scope<'s>, name: &'static str, a: Args<'s>) -> JsResult<Value<'s>> {
    let result = (|| -> JsResult<Value<'s>> {
        let page = crate::target::page_of(s)?;
        let module = subtle_module(s, &page)?;
        let args: Vec<Value<'s>> = a.iter().collect();
        let args = s.array(&args)?;
        module.get_atom("call")?.as_object().ok_or_else(unavailable)?.call(None, &[s.string(name), args.value()])
    })();
    match result {
        Err(JsError::Terminated) => Err(JsError::Terminated),
        Err(JsError::ContextDestroyed) => Err(JsError::ContextDestroyed),
        Err(e) => rejected(s, e),
        ok => ok,
    }
}

/// Adds the lazy `CryptoKey` interface name to a window or worker global.
/// (`CryptoKey` is now registered directly as a `JsClass` data property on the global.)
pub(crate) fn define_globals<W>(_def: &mut ClassDef<W>)
where
    W: JsClass,
    W::Data: WindowHost,
{
}

const CRYPTO_KEY_SLOTS: &str = "cryptoKeySlots";

pub struct CryptoKey;
impl JsClass for CryptoKey {
    const NAME: &'static str = "CryptoKey";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter_this("type", |s, _d, this| crypto_key_slot(s, this, "type"));
        def.getter_this("extractable", |s, _d, this| crypto_key_slot(s, this, "extractable"));
        def.getter_this("algorithm", |s, _d, this| crypto_key_slot(s, this, "algorithm"));
        def.getter_this("usages", |s, _d, this| crypto_key_slot(s, this, "usagesObject"));
    }
}

fn crypto_key_slot<'s>(s: &Scope<'s>, this: Object<'s>, name: &'static str) -> JsResult<Value<'s>> {
    let slots = s
        .get_hidden(this, CRYPTO_KEY_SLOTS)?
        .and_then(|v| v.as_object())
        .ok_or_else(unavailable)?;
    slots.get_atom(name)
}

pub(crate) fn make_crypto_key<'s>(s: &Scope<'s>, slots: Value<'s>) -> JsResult<Value<'s>> {
    let obj = s.wrap::<CryptoKey>((), None)?;
    s.set_hidden(obj, CRYPTO_KEY_SLOTS, slots)?;
    Ok(obj.value())
}

pub(crate) fn crypto_key_slots<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Value<'s>> {
    let Some(obj) = value.as_object() else {
        return Ok(s.undefined());
    };
    if s.unwrap::<CryptoKey>(value).is_none() {
        return Ok(s.undefined());
    }
    Ok(s.get_hidden(obj, CRYPTO_KEY_SLOTS)?.unwrap_or_else(|| s.undefined()))
}

/// Structured clone of a platform object the clone script does not know:
/// a copy when `value` is a CryptoKey of this realm, else undefined. A realm
/// that never made subtle.js has no CryptoKey, so this costs it one lookup.
pub(crate) fn clone_platform_object<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let holder = crate::worker_scope::module_holder(s, &page)?;
    let Some(module) = s.get_hidden(holder, SUBTLE_KEY)?.and_then(|v| v.as_object()) else {
        return Ok(s.undefined());
    };
    module.get_atom("cloneKey")?.as_object().ok_or_else(unavailable)?.call(None, &[value])
}

/// A CryptoKey in transit to another VM (or a session history entry): everything about it, held natively. The wire's
/// tree carries only an index into the message's list of these, so neither the bytes nor the flags that decide what
/// the receiver may do with them (`extractable`, type, usages) are values the wire's script reads or writes: that script
/// is made after page script and uses functions the page may have replaced.
#[derive(Clone)]
pub(crate) struct WireKey {
    kind: String,
    extractable: bool,
    name: String,
    length: Option<f64>,
    named_curve: Option<String>,
    modulus_length: Option<f64>,
    hash: Option<String>,
    public_exponent: Option<Vec<u8>>,
    usages: Vec<String>,
    bytes: crypto_bigint::zeroize::Zeroizing<Vec<u8>>,
}

impl WireKey {
    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }
}

/// The parts subtle.js makes of a CryptoKey of this realm: `[type, extractable, algorithm, usages, key material]`,
/// the material still a native wrapper (never bytes); `None` when `value` is not one. Costs a realm without
/// subtle.js one lookup.
fn key_parts<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Option<Value<'s>>> {
    let page = crate::target::page_of(s)?;
    let holder = crate::worker_scope::module_holder(s, &page)?;
    let Some(module) = s.get_hidden(holder, SUBTLE_KEY)?.and_then(|v| v.as_object()) else {
        return Ok(None);
    };
    let parts = module.get_atom("serializeKey")?.as_object().ok_or_else(unavailable)?.call(None, &[value])?;
    Ok((!parts.is_undefined()).then_some(parts))
}

/// The cross-VM form of a CryptoKey of this realm (`worker_wire.js`): a [`WireKey`] in the message's native list and
/// its index as the value the tree holds. `None` when `value` is not a key.
pub(crate) fn serialize_key<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Option<Value<'s>>> {
    let Some(parts) = key_parts(s, value)? else { return Ok(None) };
    let bad = || JsError::dom("DataCloneError", "Malformed CryptoKey");
    let list = parts.as_object().ok_or_else(bad)?;
    let alg = list.get_index(2)?.as_object().ok_or_else(bad)?;
    let text = |o: &Object<'_>, name: &'static str| -> JsResult<Option<String>> {
        let v = o.get_atom(name)?;
        Ok(v.as_string())
    };
    let number = |o: &Object<'_>, name: &'static str| -> JsResult<Option<f64>> {
        let v = o.get_atom(name)?;
        if v.is_number() { Ok(Some(v.to_number()?)) } else { Ok(None) }
    };
    let usages = list.get_index(3)?.as_object().ok_or_else(bad)?;
    let mut names = Vec::new();
    for i in 0..usages.get_atom("length")?.to_number()? as u32 {
        names.push(usages.get_index(i)?.as_string().ok_or_else(bad)?);
    }
    let exponent = alg.get_atom("publicExponent")?;
    let key = WireKey {
        kind: list.get_index(0)?.as_string().ok_or_else(bad)?,
        extractable: list.get_index(1)?.to_bool(),
        name: text(&alg, "name")?.ok_or_else(bad)?,
        length: number(&alg, "length")?,
        named_curve: text(&alg, "namedCurve")?,
        modulus_length: number(&alg, "modulusLength")?,
        hash: text(&alg, "hash")?,
        public_exponent: if exponent.is_undefined() { None } else { crate::encoding::buffer_source_bytes(s, exponent)? },
        usages: names,
        bytes: crypto_bigint::zeroize::Zeroizing::new(crate::crypto_subtle::clone_bytes(s, list.get_index(4)?)?),
    };
    Ok(Some(s.number(crate::structured_clone::wire_push_key(key) as f64)))
}

/// Resolve a genuine same-origin sibling key through its realm's private brand and the normal CryptoKey
/// serialization, preserving extractability. Both realms are on this thread: the key material is shared natively
/// (immutable), only the metadata is cloned.
pub(crate) fn foreign_key<'s>(s: &Scope<'s>, value: Value<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    let held = Persistent::new(s, value);
    for realm in page.sibling_realms(s) {
        let Ok(owner) = realm.scope() else { continue };
        let Ok(other) = crate::target::page_of(&owner) else { continue };
        if other.is_disposed() || other.origin_key() != page.origin_key() { continue; }
        let Some(parts) = key_parts(&owner, held.get(&owner))? else { continue };
        let list = parts.as_object().ok_or_else(unavailable)?;
        let material = crate::crypto_subtle::shared_material(&owner, list.get_index(4)?)?;
        list.set_index(4, owner.number(0.0))?;
        let parts = Persistent::new(&owner, parts);
        let local = crate::structured_clone::clone_value(s, parts.get(s), s.undefined())?;
        let local_list = local.as_object().ok_or_else(unavailable)?;
        local_list.set_index(4, crate::crypto_subtle::material_handle(s, material)?)?;
        return finish_key(s, local);
    }
    Ok(s.undefined())
}

/// The CryptoKey, in this realm, of the [`WireKey`] a message's tree names by `index`: the parts subtle.js reads are
/// made here, from the native record, with the bytes as new native key material.
pub(crate) fn deserialize_key<'s>(s: &Scope<'s>, index: Value<'s>) -> JsResult<Value<'s>> {
    let bad = || JsError::dom("DataCloneError", "Malformed CryptoKey");
    if !index.is_number() {
        return Err(bad());
    }
    let key = crate::structured_clone::wire_key(index.to_number()? as usize).ok_or_else(bad)?;
    let alg = s.object();
    alg.set("name", s.string(&key.name))?;
    if let Some(length) = key.length {
        alg.set("length", s.number(length))?;
    }
    if let Some(curve) = &key.named_curve {
        alg.set("namedCurve", s.string(curve))?;
    }
    if let Some(bits) = key.modulus_length {
        alg.set("modulusLength", s.number(bits))?;
    }
    if let Some(hash) = &key.hash {
        alg.set("hash", s.string(hash))?;
    }
    if let Some(exponent) = &key.public_exponent {
        alg.set("publicExponent", crate::encoding::uint8_array(s, exponent)?)?;
    }
    let usages: Vec<Value<'s>> = key.usages.iter().map(|u| s.string(u)).collect();
    let parts = s.array(&[
        s.string(&key.kind),
        s.boolean(key.extractable),
        alg.value(),
        s.array(&usages)?.value(),
        crate::crypto_subtle::key_handle(s, key.bytes.to_vec())?,
    ])?;
    finish_key(s, parts.value())
}

/// The CryptoKey of parts whose key material is already native (making the realm's subtle.js if it has none yet).
fn finish_key<'s>(s: &Scope<'s>, parts: Value<'s>) -> JsResult<Value<'s>> {
    let page = crate::target::page_of(s)?;
    // CryptoKey is `[SecureContext, Serializable]`: an insecure receiver cannot deserialize one.
    if !crate::secure_context::secure(s, &page) {
        return Err(JsError::dom("DataCloneError", "A CryptoKey cannot be deserialized in an insecure context."));
    }
    let module = subtle_module(s, &page)?;
    module.get_atom("deserializeKey")?.as_object().ok_or_else(unavailable)?.call(None, &[parts])
}

/// `window.crypto` (one Crypto object per realm).
pub fn crypto_value<'s>(s: &Scope<'s>) -> JsResult<Value<'s>> {
    let key = IdentityKey(1 << 55, 1);
    let page = crate::target::page_of(s)?;
    crate::window::same_object(s, &page, key, || s.wrap::<Crypto>((), Some(key)))
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<Crypto>();
    engine.register::<SubtleCrypto>();
    engine.register::<CryptoKey>();
    crate::crypto_subtle::register(engine);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uuid_shape() {
        let u = random_uuid().unwrap();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(u, random_uuid().unwrap());
    }
}
