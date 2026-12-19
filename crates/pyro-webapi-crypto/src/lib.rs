//! The native half of `crypto.subtle` beyond `digest`: byte-in, byte-out
//! primitives that subtle.js (the WebIDL and Web Crypto algorithm steps, made
//! on a realm's first SubtleCrypto call or `CryptoKey` read) calls through a
//! `natives` object. Key material is held here, in [`KeyHandle`] wrappers that
//! subtle.js keeps in a CryptoKey's private slots and hands back to these
//! primitives (raw secret bytes; PKCS #8 / SPKI DER for EC and RSA keys; the 32
//! raw bytes for Ed25519 and X25519; the seed or encapsulation key for the
//! KEMs): the bytes of a key never become a value script can observe, so a
//! page that replaced `Uint8Array`, `Array.prototype` or `JSON.parse` before
//! the first Web Crypto call learns nothing of a non-extractable key. A key is
//! structured-cloned by sharing (same realm) or by moving its bytes across the
//! realm boundary natively (crypto.rs `serialize_key`).
//!
//! Errors carry the Web Crypto exception names: DataError for key data that
//! does not parse, OperationError for a failed operation.

use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use base64::Engine as _;
use ghash::universal_hash::UniversalHash;
use pyro_js::{JsError, JsResult, Object, Scope, Value};
use rsa::{PrivateKey as RsaPrivateKey, PublicKey as RsaPublicKey};
use crypto_bigint::zeroize::{Zeroize, Zeroizing};
use std::rc::Rc;

pub mod dbsc;

/// Generates a random P-256 secret key from the OS CSPRNG.
pub fn random_p256_secret() -> p256::SecretKey {
    p256::SecretKey::random(&mut rand_core::UnwrapErr(rsa::OsRng::new()))
}
#[cfg(target_arch = "aarch64")]
mod aes_armv8;
mod argon2;
mod curve448;
mod hybrid;
#[cfg(test)]
mod hybrid_vectors;
mod keccak;
mod mldsa;
mod mlkem;
#[cfg(test)]
mod mlkem_vectors;
mod ocb;
mod rsa;

/// Host callbacks for JS buffer conversions, installed once by `register`.
#[derive(Clone, Copy)]
pub struct BufferHost {
    pub buffer_source_bytes: for<'s> fn(&Scope<'s>, Value<'s>) -> JsResult<Option<Vec<u8>>>,
    pub with_buffer_source_bytes: for<'s> fn(&Scope<'s>, Value<'s>, &mut dyn FnMut(&[u8])) -> JsResult<bool>,
    pub array_buffer: for<'s> fn(&Scope<'s>, &[u8]) -> JsResult<Value<'s>>,
    pub uint8_array: for<'s> fn(&Scope<'s>, &[u8]) -> JsResult<Value<'s>>,
}

static HOST: std::sync::OnceLock<BufferHost> = std::sync::OnceLock::new();

fn host() -> &'static BufferHost {
    HOST.get().expect("pyro_webapi_crypto::register must be called before SubtleCrypto")
}

fn data_error(message: impl Into<String>) -> JsError {
    JsError::dom("DataError", message)
}

pub fn operation_error(message: impl Into<String>) -> JsError {
    JsError::dom("OperationError", message)
}

fn bytes_arg(s: &Scope<'_>, v: Value<'_>) -> JsResult<Vec<u8>> {
    (host().buffer_source_bytes)(s, v)?.ok_or_else(|| JsError::Type("expected a BufferSource".into()))
}

fn with_bytes_arg<R>(s: &Scope<'_>, v: Value<'_>, f: impl FnOnce(&[u8]) -> R) -> JsResult<R> {
    let mut f = Some(f);
    let mut out = None;
    let ok = (host().with_buffer_source_bytes)(s, v, &mut |bytes| {
        if let Some(f) = f.take() {
            out = Some(f(bytes));
        }
    })?;
    if !ok {
        return Err(JsError::Type("expected a BufferSource".into()));
    }
    Ok(out.expect("with_buffer_source_bytes invokes callback once when returning true"))
}

fn buffer<'s>(s: &Scope<'s>, bytes: &[u8]) -> JsResult<Value<'s>> {
    (host().array_buffer)(s, bytes)
}

/// Key material held natively. A CryptoKey's bytes (secret bytes; PKCS #8 or SPKI DER for EC and RSA keys; the raw
/// 32 bytes of Ed25519 and X25519; the seed or encapsulation key of the KEMs) live in one of these, behind a wrapper
/// that no script can name: subtle.js keeps the wrapper in the key's private slots and hands it back to the natives
/// below, so the bytes of a key, extractable or not, are never a value of the page's language (a typed array built by
/// a constructor the page replaced, an array iterated through a replaced iterator, a JSON text parsed by a replaced
/// `JSON.parse`). Only `reveal*` turn them into page-visible values, and subtle.js calls those for extractable keys
/// and for the derived bits a caller asked for. The bytes are zeroed when the last reference goes.
pub struct KeyMaterial {
    bytes: Rc<Zeroizing<Vec<u8>>>,
    cache: std::cell::OnceCell<CachedKey>,
}

enum CachedKey {
    RsaPrivate(RsaPrivateKey),
    RsaPublic(RsaPublicKey),
    MlDsa(Box<mldsa::ExpandedKey>),
    MlDsaPublic(Box<mldsa::ExpandedPublicKey>),
    MlKem(mlkem::CachedDecapsKey),
    MlKemEncaps(mlkem::CachedEncapsKey),
    Hybrid(hybrid::CachedDecapsKey),
    HybridEncaps(Box<hybrid::CachedEncapsKey>),
    Kmac(Box<keccak::CachedKmac>),
    Ed25519Sign(ring::signature::Ed25519KeyPair),
    Ed25519Verify(Option<ed25519_dalek::VerifyingKey>),
    Ed448Sign(Box<curve448::Ed448SigningKey>),
    Ed448Verify(Box<curve448::Ed448VerifyingKey>),
    Aes(Aes),
    AesOcb(Box<ocb::CachedOcbKey>),
    AesGcm { ring: Option<ring::aead::LessSafeKey>, fallback: std::cell::OnceCell<GcmFallbackKey> },
    RingAead(ring::aead::LessSafeKey),
    Hmac { hash: Hash, key: HmacKey },
    P256Sign {
        ring: Option<ring::signature::EcdsaKeyPair>,
        fallback: std::cell::OnceCell<p256::ecdsa::SigningKey>,
    },
    P256Verify {
        uncompressed: [u8; 65],
        fallback: std::cell::OnceCell<p256::ecdsa::VerifyingKey>,
    },
    P256Secret(p256::SecretKey),
    P256Public(p256::PublicKey),
    P384Sign {
        ring: Option<ring::signature::EcdsaKeyPair>,
        fallback: std::cell::OnceCell<p384::ecdsa::SigningKey>,
    },
    P384Verify {
        uncompressed: [u8; 97],
        fallback: std::cell::OnceCell<p384::ecdsa::VerifyingKey>,
    },
    P384Secret(p384::SecretKey),
    P384Public(p384::PublicKey),
    P521Sign(p521::ecdsa::SigningKey),
    P521Verify(p521::ecdsa::VerifyingKey),
    P521Secret(p521::SecretKey),
    P521Public(p521::PublicKey),
}

impl KeyMaterial {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes: Rc::new(Zeroizing::new(bytes)), cache: std::cell::OnceCell::new() }
    }

    fn from_rc(bytes: Rc<Zeroizing<Vec<u8>>>) -> Self {
        Self { bytes, cache: std::cell::OnceCell::new() }
    }

    fn get_or_init<'a>(&'a self, init: impl FnOnce(&[u8]) -> JsResult<CachedKey>) -> JsResult<&'a CachedKey> {
        if let Some(cached) = self.cache.get() {
            return Ok(cached);
        }
        let val = init(&self.bytes)?;
        let _ = self.cache.set(val);
        Ok(self.cache.get().expect("just set"))
    }
}

pub struct KeyHandle;

impl pyro_js::JsClass for KeyHandle {
    const NAME: &'static str = "KeyMaterial";
    type Data = KeyMaterial;
    type Parent = pyro_js::NoParent;
    fn define(def: &mut pyro_js::ClassDef<Self>) {
        def.not_exposed();
    }
}

pub fn register(engine: &pyro_js::Engine, buffer_host: BufferHost) {
    let _ = HOST.set(buffer_host);
    engine.register::<KeyHandle>();
}

/// A new key material wrapper over `bytes`.
pub fn key_handle<'s>(s: &Scope<'s>, bytes: Vec<u8>) -> JsResult<Value<'s>> {
    Ok(s.wrap::<KeyHandle>(KeyMaterial::new(bytes), None)?.value())
}

/// The bytes of a key material wrapper; anything else (an object the page made, a buffer) is a TypeError.
pub fn key_bytes(s: &Scope<'_>, v: Value<'_>) -> JsResult<Rc<Zeroizing<Vec<u8>>>> {
    let key = s.unwrap::<KeyHandle>(v).ok_or_else(|| JsError::Type("expected key material".into()))?;
    Ok(Rc::clone(&key.bytes))
}

/// A copy of the bytes a key material wrapper holds, for the structured clone of a CryptoKey.
pub fn clone_bytes(s: &Scope<'_>, v: Value<'_>) -> JsResult<Vec<u8>> {
    Ok(key_bytes(s, v)?.to_vec())
}

/// The key material a wrapper of this realm holds, to hand to another realm of the same thread (immutable: shared).
pub fn shared_material(s: &Scope<'_>, v: Value<'_>) -> JsResult<Rc<Zeroizing<Vec<u8>>>> {
    key_bytes(s, v)
}

/// A wrapper in this realm over key material `shared_material` took from another.
pub fn material_handle<'s>(s: &Scope<'s>, material: Rc<Zeroizing<Vec<u8>>>) -> JsResult<Value<'s>> {
    Ok(s.wrap::<KeyHandle>(KeyMaterial::from_rc(material), None)?.value())
}

/// Key material over the bytes of the Uint8Array `v` (a DataCloneError for anything else).
pub fn key_from_uint8_array<'s>(s: &Scope<'s>, v: Value<'s>) -> JsResult<Value<'s>> {
    let bad = || JsError::dom("DataCloneError", "Malformed CryptoKey");
    let object = v.as_object().ok_or_else(bad)?;
    let mut exception = std::ptr::null();
    // SAFETY: `object` is a live object of this realm, rooted by the caller's frame.
    let kind = unsafe {
        pyro_js::sys::JSValueGetTypedArrayType(s.ctx(), object.as_raw() as pyro_js::sys::JSValueRef, &mut exception)
    };
    if !exception.is_null() || kind != pyro_js::sys::kJSTypedArrayTypeUint8Array {
        return Err(bad());
    }
    key_handle(s, bytes_arg(s, v)?)
}

/// The bytes of argument `v` of a native: a key material wrapper's, else a BufferSource's (what the page passed).
fn bytes_or_key(s: &Scope<'_>, v: Value<'_>) -> JsResult<Vec<u8>> {
    match s.unwrap::<KeyHandle>(v) {
        Some(key) => Ok(key.bytes.to_vec()),
        None => bytes_arg(s, v),
    }
}

/// A native result as the caller asked for it: the output of a derivation as a key material wrapper when `keep`
/// (the bytes become a key and never reach script), else an ArrayBuffer (a result the caller receives).
fn emit<'s>(s: &Scope<'s>, bytes: Vec<u8>, keep: Value<'_>) -> JsResult<Value<'s>> {
    if keep.to_bool() {
        key_handle(s, bytes)
    } else {
        buffer(s, &bytes)
    }
}

/// The first `bits` bits of `bytes` (all of them for no length), the unused low bits of the last byte zeroed.
fn truncated(bytes: &[u8], bits: Value<'_>) -> JsResult<Vec<u8>> {
    if bits.is_null() || bits.is_undefined() {
        return truncate_bits(bytes, None);
    }
    truncate_bits(bytes, Some(u32_arg(bits)? as usize))
}

fn truncate_bits(bytes: &[u8], bits: Option<usize>) -> JsResult<Vec<u8>> {
    let Some(bits) = bits else { return Ok(bytes.to_vec()) };
    if bits > bytes.len() * 8 {
        return Err(operation_error("The length is larger than the derived secret"));
    }
    let mut out = bytes[..bits.div_ceil(8)].to_vec();
    if bits % 8 != 0 {
        let last = out.len() - 1;
        out[last] &= 0xffu8 << (8 - bits % 8);
    }
    Ok(out)
}

/// A JWK `k` member as `atob` reads it once the URL alphabet is mapped back: no padding, unused trailing bits dropped.
fn unb64_forgiving(text: &str) -> JsResult<Vec<u8>> {
    use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
    use base64::engine::DecodePaddingMode;
    const ENGINE: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireNone),
    );
    ENGINE.decode(text).map_err(|_| data_error("The JWK member is not valid base64url"))
}

/// A JSON value as `ToString` makes it (the JWK members of an unwrapped key are converted as `jsonWebKey` converts them).
fn json_to_string(v: &serde_json::Value) -> String {
    use serde_json::Value as J;
    match v {
        J::String(s) => s.clone(),
        J::Null => "null".into(),
        J::Bool(b) => b.to_string(),
        J::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i128),
            Some(f) => f.to_string(),
            None => n.to_string(),
        },
        J::Array(items) => items.iter().map(|i| if i.is_null() { String::new() } else { json_to_string(i) }).collect::<Vec<_>>().join(","),
        J::Object(_) => "[object Object]".into(),
    }
}

/// The JWK members whose text is key material: an unwrapped key's stay native (a wrapper over the member's text,
/// decoded when a key is made from it, as a string would be).
const SECRET_JWK_MEMBERS: [&str; 8] = ["d", "dp", "dq", "k", "p", "priv", "q", "qi"];
const JWK_MEMBERS: [&str; 20] = [
    "alg", "crv", "d", "dp", "dq", "e", "ext", "k", "key_ops", "kty", "n", "oth", "p", "priv", "pub", "q", "qi", "use", "x", "y",
];

/// `parseJwk(bytes or key material)`: the JsonWebKey a wrapped key's plaintext holds, as the object subtle.js's
/// `jsonWebKey` makes of a page's: strings for the members, a boolean `ext`, an array of strings `key_ops`, `oth`
/// only as present. The members that are key material are wrappers, never strings.
fn parse_jwk<'s>(s: &Scope<'s>, source: Value<'s>) -> JsResult<Value<'s>> {
    let bytes = Zeroizing::new(bytes_or_key(s, source)?);
    // TextDecoder('utf-8', {fatal: true}) drops one leading byte order mark.
    let text: &[u8] = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&bytes[..]);
    let not_jwk = || data_error("The unwrapped key is not a JSON Web Key");
    let parsed: serde_json::Value = serde_json::from_slice(text).map_err(|_| not_jwk())?;
    let members = parsed.as_object().ok_or_else(not_jwk)?;
    if !members.contains_key("kty") {
        return Err(not_jwk());
    }
    let out = s.object();
    // No prototype: nothing the page put on Object.prototype is reached when subtle.js looks a member up.
    out.set_prototype(s.null());
    for name in JWK_MEMBERS {
        let Some(value) = members.get(name) else { continue };
        let converted = match name {
            "ext" => s.boolean(match value {
                serde_json::Value::Null => false,
                serde_json::Value::Bool(b) => *b,
                serde_json::Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
                serde_json::Value::String(t) => !t.is_empty(),
                _ => true,
            }),
            "oth" => s.boolean(true),
            "key_ops" => {
                let items: Vec<String> = match value {
                    serde_json::Value::Array(list) => list.iter().map(|i| if i.is_null() { "null".into() } else { json_to_string(i) }).collect(),
                    _ => return Err(JsError::Type("The provided value cannot be converted to a sequence.".into())),
                };
                let values: Vec<Value<'s>> = items.iter().map(|i| s.string(i)).collect();
                s.array(&values)?.value()
            }
            name if SECRET_JWK_MEMBERS.contains(&name) => {
                key_handle(s, json_to_string(value).into_bytes())?
            }
            _ => s.string(&json_to_string(value)),
        };
        out.set(name, converted)?;
    }
    Ok(out.value())
}

fn str_arg(v: Value<'_>) -> JsResult<String> {
    v.as_string().ok_or_else(|| JsError::Type("expected a string".into()))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A JWK member: base64url without padding (RFC 7518).
fn unb64(text: &str) -> JsResult<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| data_error("The JWK member is not valid base64url"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn parse(v: Value<'_>) -> JsResult<Hash> {
        Ok(match str_arg(v)?.as_str() {
            "SHA-1" => Hash::Sha1,
            "SHA-256" => Hash::Sha256,
            "SHA-384" => Hash::Sha384,
            "SHA-512" => Hash::Sha512,
            other => return Err(JsError::dom("NotSupportedError", format!("Unrecognized hash '{other}'"))),
        })
    }

    fn ring_digest_alg(self) -> &'static ring::digest::Algorithm {
        match self {
            Hash::Sha1 => &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
            Hash::Sha256 => &ring::digest::SHA256,
            Hash::Sha384 => &ring::digest::SHA384,
            Hash::Sha512 => &ring::digest::SHA512,
        }
    }

    fn ring_hmac_alg(self) -> ring::hmac::Algorithm {
        match self {
            Hash::Sha1 => ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            Hash::Sha256 => ring::hmac::HMAC_SHA256,
            Hash::Sha384 => ring::hmac::HMAC_SHA384,
            Hash::Sha512 => ring::hmac::HMAC_SHA512,
        }
    }

    fn ring_hkdf_alg(self) -> ring::hkdf::Algorithm {
        match self {
            Hash::Sha1 => ring::hkdf::HKDF_SHA1_FOR_LEGACY_USE_ONLY,
            Hash::Sha256 => ring::hkdf::HKDF_SHA256,
            Hash::Sha384 => ring::hkdf::HKDF_SHA384,
            Hash::Sha512 => ring::hkdf::HKDF_SHA512,
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        if self == Hash::Sha1 {
            #[cfg(target_arch = "aarch64")]
            if let Some(d) = aes_armv8::sha1_digest(data) {
                return d.to_vec();
            }
            use sha1::Digest as _;
            return sha1::Sha1::digest(data).to_vec();
        }
        ring::digest::digest(self.ring_digest_alg(), data).as_ref().to_vec()
    }
}

// ----- AES ---------------------------------------------------------------

enum Aes {
    #[cfg(target_arch = "aarch64")]
    Armv8(Box<aes_armv8::Armv8Aes>),
    A128(aes::Aes128),
    A192(aes::Aes192),
    A256(aes::Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> JsResult<Aes> {
        if !matches!(key.len(), 16 | 24 | 32) {
            return Err(operation_error("AES key data must be 128, 192 or 256 bits"));
        }
        #[cfg(target_arch = "aarch64")]
        if aes_armv8::Armv8Aes::is_available() {
            // SAFETY: `is_available()` verified FEAT_AES and length is 16/24/32.
            return Ok(Aes::Armv8(Box::new(unsafe { aes_armv8::Armv8Aes::new(key) })));
        }
        Ok(match key.len() {
            16 => Aes::A128(aes::Aes128::new_from_slice(key).expect("16-byte key")),
            24 => Aes::A192(aes::Aes192::new_from_slice(key).expect("24-byte key")),
            32 => Aes::A256(aes::Aes256::new_from_slice(key).expect("32-byte key")),
            _ => unreachable!(),
        })
    }

    fn encrypt(&self, block: &mut [u8; 16]) {
        match self {
            #[cfg(target_arch = "aarch64")]
            Aes::Armv8(c) => unsafe { c.encrypt_block(block) },
            Aes::A128(c) => c.encrypt_block(aes::Block::from_mut_slice(block)),
            Aes::A192(c) => c.encrypt_block(aes::Block::from_mut_slice(block)),
            Aes::A256(c) => c.encrypt_block(aes::Block::from_mut_slice(block)),
        }
    }

    fn decrypt(&self, block: &mut [u8; 16]) {
        match self {
            #[cfg(target_arch = "aarch64")]
            Aes::Armv8(c) => unsafe { c.decrypt_block(block) },
            Aes::A128(c) => c.decrypt_block(aes::Block::from_mut_slice(block)),
            Aes::A192(c) => c.decrypt_block(aes::Block::from_mut_slice(block)),
            Aes::A256(c) => c.decrypt_block(aes::Block::from_mut_slice(block)),
        }
    }

    fn encrypt_blocks(&self, blocks: &mut [aes::Block]) {
        match self {
            #[cfg(target_arch = "aarch64")]
            Aes::Armv8(c) => unsafe { c.encrypt_blocks(blocks) },
            Aes::A128(c) => c.encrypt_blocks(blocks),
            Aes::A192(c) => c.encrypt_blocks(blocks),
            Aes::A256(c) => c.encrypt_blocks(blocks),
        }
    }

    fn decrypt_blocks(&self, blocks: &mut [aes::Block]) {
        match self {
            #[cfg(target_arch = "aarch64")]
            Aes::Armv8(c) => unsafe { c.decrypt_blocks(blocks) },
            Aes::A128(c) => c.decrypt_blocks(blocks),
            Aes::A192(c) => c.decrypt_blocks(blocks),
            Aes::A256(c) => c.decrypt_blocks(blocks),
        }
    }
}

struct GcmFallbackKey {
    aes: Aes,
    h: [u8; 16],
    #[cfg(target_arch = "aarch64")]
    pmull: Option<Box<aes_armv8::PmullGhashKey>>,
}

impl GcmFallbackKey {
    fn new(key: &[u8]) -> JsResult<Self> {
        let aes = Aes::new(key)?;
        let mut h = [0u8; 16];
        aes.encrypt(&mut h);
        #[cfg(target_arch = "aarch64")]
        let pmull = if aes_armv8::PmullGhashKey::is_available() {
            // SAFETY: `is_available()` checked FEAT_AES / PMULL.
            Some(Box::new(unsafe { aes_armv8::PmullGhashKey::new(&h) }))
        } else {
            None
        };
        Ok(Self {
            aes,
            h,
            #[cfg(target_arch = "aarch64")]
            pmull,
        })
    }

    fn ghash(&self, aad: &[u8], data: &[u8]) -> [u8; 16] {
        #[cfg(target_arch = "aarch64")]
        if let Some(pmull) = &self.pmull {
            return unsafe { pmull.ghash(aad, data) };
        }
        gcm_ghash(&self.h, aad, data)
    }
}

#[inline]
fn xor_into(out: &mut [u8], keystream: &[u8]) {
    let n = out.len().min(keystream.len());
    let mut o_chunks = out[..n].chunks_exact_mut(8);
    let mut k_chunks = keystream[..n].chunks_exact(8);
    for (o, k) in o_chunks.by_ref().zip(k_chunks.by_ref()) {
        let a = u64::from_ne_bytes(o.try_into().expect("8 bytes"));
        let b = u64::from_ne_bytes(k.try_into().expect("8 bytes"));
        o.copy_from_slice(&(a ^ b).to_ne_bytes());
    }
    for (o, k) in o_chunks.into_remainder().iter_mut().zip(k_chunks.remainder()) {
        *o ^= k;
    }
}

/// AES-CBC with PKCS #7 padding.
fn aes_cbc_with(cipher: &Aes, encrypt: bool, iv: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    let mut chain: [u8; 16] = iv.try_into().map_err(|_| operation_error("The AES-CBC iv must be 16 bytes"))?;
    if encrypt {
        let pad = 16 - data.len() % 16;
        let mut out = Vec::with_capacity(data.len() + pad);
        out.extend_from_slice(data);
        out.resize(data.len() + pad, pad as u8);
        #[cfg(target_arch = "aarch64")]
        if let Aes::Armv8(c) = cipher {
            unsafe { c.cbc_encrypt_in_place(chain, &mut out) };
            return Ok(out);
        }
        for block in out.chunks_exact_mut(16) {
            xor_into(block, &chain);
            let b: &mut [u8; 16] = block.try_into().expect("16-byte chunk");
            cipher.encrypt(b);
            chain = *b;
        }
        Ok(out)
    } else {
        if data.is_empty() || !data.len().is_multiple_of(16) {
            return Err(operation_error("The AES-CBC ciphertext is not a multiple of the block size"));
        }
        let mut out = vec![0u8; data.len()];
        #[cfg(target_arch = "aarch64")]
        if let Aes::Armv8(c) = cipher {
            unsafe { c.cbc_decrypt(chain, data, &mut out) };
        } else {
            aes_cbc_decrypt_generic(cipher, chain, data, &mut out);
        }
        #[cfg(not(target_arch = "aarch64"))]
        aes_cbc_decrypt_generic(cipher, chain, data, &mut out);
        let pad = *out.last().expect("non-empty") as usize;
        if pad == 0 || pad > 16 || out[out.len() - pad..].iter().any(|&p| p as usize != pad) {
            return Err(operation_error("The AES-CBC padding is invalid"));
        }
        out.truncate(out.len() - pad);
        Ok(out)
    }
}

fn aes_cbc_decrypt_generic(cipher: &Aes, mut chain: [u8; 16], data: &[u8], out: &mut [u8]) {
    let mut buf = [aes::Block::default(); 8];
    let mut src_chunks = data.chunks_exact(128);
    let mut dst_chunks = out.chunks_exact_mut(128);
    for (src_batch, dst_batch) in src_chunks.by_ref().zip(dst_chunks.by_ref()) {
        for (i, c) in src_batch.chunks_exact(16).enumerate() {
            buf[i].copy_from_slice(c);
        }
        cipher.decrypt_blocks(&mut buf);
        for (i, (c, out_blk)) in src_batch.chunks_exact(16).zip(dst_batch.chunks_exact_mut(16)).enumerate() {
            out_blk.copy_from_slice(&buf[i]);
            xor_into(out_blk, &chain);
            chain.copy_from_slice(c);
        }
    }
    let src_rem = src_chunks.remainder();
    let dst_rem = dst_chunks.into_remainder();
    let rem_blocks = src_rem.len() / 16;
    if rem_blocks > 0 {
        for (i, c) in src_rem.chunks_exact(16).enumerate() {
            buf[i].copy_from_slice(c);
        }
        cipher.decrypt_blocks(&mut buf[..rem_blocks]);
        for (i, (c, out_blk)) in src_rem.chunks_exact(16).zip(dst_rem.chunks_exact_mut(16)).enumerate() {
            out_blk.copy_from_slice(&buf[i]);
            xor_into(out_blk, &chain);
            chain.copy_from_slice(c);
        }
    }
}

#[cfg(test)]
fn aes_cbc(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    aes_cbc_with(&Aes::new(key)?, encrypt, iv, data)
}

/// AES-CTR: the rightmost `length` bits of `counter` count blocks, wrapping
/// within those bits; a counter that would repeat is an OperationError.
fn aes_ctr_with(cipher: &Aes, counter: &[u8], length: u32, data: &[u8]) -> JsResult<Vec<u8>> {
    let counter: [u8; 16] = counter.try_into().map_err(|_| operation_error("The AES-CTR counter must be 16 bytes"))?;
    if length == 0 || length > 128 {
        return Err(operation_error("The AES-CTR length must be between 1 and 128"));
    }
    let blocks = data.len().div_ceil(16) as u128;
    if length < 128 && blocks > (1u128 << length) {
        return Err(operation_error("The AES-CTR counter would repeat"));
    }
    let mask = if length == 128 { u128::MAX } else { (1u128 << length) - 1 };
    let mut value = u128::from_be_bytes(counter);
    #[cfg(target_arch = "aarch64")]
    if let Aes::Armv8(hw) = cipher {
        let mut out = vec![0u8; data.len()];
        unsafe { hw.ctr_xor(value, mask, data, &mut out) };
        return Ok(out);
    }
    let mut out = data.to_vec();
    let mut buf = [aes::Block::default(); 8];
    let mut chunks8 = out.chunks_exact_mut(128);
    for batch in chunks8.by_ref() {
        for b in &mut buf {
            b.copy_from_slice(&value.to_be_bytes());
            value = (value & !mask) | (value.wrapping_add(1) & mask);
        }
        cipher.encrypt_blocks(&mut buf);
        for (dst, ks) in batch.chunks_exact_mut(16).zip(&buf) {
            xor_into(dst, ks);
        }
    }
    let rem = chunks8.into_remainder();
    let rem_blocks = rem.len().div_ceil(16);
    if rem_blocks > 0 {
        for b in &mut buf[..rem_blocks] {
            b.copy_from_slice(&value.to_be_bytes());
            value = (value & !mask) | (value.wrapping_add(1) & mask);
        }
        cipher.encrypt_blocks(&mut buf[..rem_blocks]);
        for (dst, ks) in rem.chunks_mut(16).zip(&buf[..rem_blocks]) {
            xor_into(dst, ks);
        }
    }
    Ok(out)
}

#[cfg(test)]
fn aes_ctr(key: &[u8], counter: &[u8], length: u32, data: &[u8]) -> JsResult<Vec<u8>> {
    aes_ctr_with(&Aes::new(key)?, counter, length, data)
}

fn gcm_ghash(h: &[u8; 16], aad: &[u8], data: &[u8]) -> [u8; 16] {
    let mut g = ghash::GHash::new(h.into());
    g.update_padded(aad);
    g.update_padded(data);
    let mut lengths = [0u8; 16];
    lengths[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
    lengths[8..].copy_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    g.update(&[lengths.into()]);
    g.finalize().into()
}

/// GCTR from counter block `j`, incrementing its last 32 bits.
fn gcm_ctr(cipher: &Aes, mut j: [u8; 16], data: &mut [u8]) {
    let mut buf = [aes::Block::default(); 8];
    let mut n = u32::from_be_bytes(j[12..].try_into().expect("4 bytes"));
    let mut chunks8 = data.chunks_exact_mut(128);
    for batch in chunks8.by_ref() {
        for b in &mut buf {
            n = n.wrapping_add(1);
            j[12..].copy_from_slice(&n.to_be_bytes());
            b.copy_from_slice(&j);
        }
        cipher.encrypt_blocks(&mut buf);
        for (dst, ks) in batch.chunks_exact_mut(16).zip(&buf) {
            xor_into(dst, ks);
        }
    }
    let rem = chunks8.into_remainder();
    let rem_blocks = rem.len().div_ceil(16);
    if rem_blocks > 0 {
        for b in &mut buf[..rem_blocks] {
            n = n.wrapping_add(1);
            j[12..].copy_from_slice(&n.to_be_bytes());
            b.copy_from_slice(&j);
        }
        cipher.encrypt_blocks(&mut buf[..rem_blocks]);
        for (dst, ks) in rem.chunks_mut(16).zip(&buf[..rem_blocks]) {
            xor_into(dst, ks);
        }
    }
}

/// AES-GCM (NIST SP 800-38D) for any IV length and the tag lengths Web
/// Crypto allows; the tag follows the ciphertext.
fn aes_gcm_ring(ring_key: &ring::aead::LessSafeKey, encrypt: bool, iv: &[u8], data: &[u8], aad: &[u8]) -> JsResult<Vec<u8>> {
    use ring::aead::{Aad, Nonce};
    let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| operation_error("Invalid AES-GCM iv"))?;
    let aad = Aad::from(aad);
    if encrypt {
        let mut out = Vec::with_capacity(data.len() + 16);
        out.extend_from_slice(data);
        ring_key
            .seal_in_place_append_tag(nonce, aad, &mut out)
            .map_err(|_| operation_error("AES-GCM encryption failed"))?;
        Ok(out)
    } else {
        if data.len() < 16 {
            return Err(operation_error("The AES-GCM ciphertext is shorter than its tag"));
        }
        let mut out = data.to_vec();
        let plain_len = ring_key
            .open_in_place(nonce, aad, &mut out)
            .map_err(|_| operation_error("The AES-GCM authentication tag does not match"))?
            .len();
        out.truncate(plain_len);
        Ok(out)
    }
}

fn aes_gcm_fallback(key: &GcmFallbackKey, encrypt: bool, iv: &[u8], data: &[u8], aad: &[u8], tag_bytes: usize) -> JsResult<Vec<u8>> {
    if iv.is_empty() {
        return Err(operation_error("The AES-GCM iv must not be empty"));
    }
    let j0: [u8; 16] = if iv.len() == 12 {
        let mut j = [0u8; 16];
        j[..12].copy_from_slice(iv);
        j[15] = 1;
        j
    } else {
        key.ghash(&[], iv)
    };
    let mut tag_mask = j0;
    key.aes.encrypt(&mut tag_mask);
    if encrypt {
        let mut out = vec![0u8; data.len() + tag_bytes];
        let mut tag;
        #[cfg(target_arch = "aarch64")]
        if let (Aes::Armv8(hw), Some(pmull)) = (&key.aes, &key.pmull) {
            tag = unsafe { hw.gcm_crypt_and_ghash(pmull, true, j0, aad, data, &mut out[..data.len()]) };
        } else if let Aes::Armv8(hw) = &key.aes {
            unsafe { hw.gcm_ctr_xor(j0, data, &mut out[..data.len()]) };
            tag = key.ghash(aad, &out[..data.len()]);
        } else {
            out[..data.len()].copy_from_slice(data);
            gcm_ctr(&key.aes, j0, &mut out[..data.len()]);
            tag = key.ghash(aad, &out[..data.len()]);
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            out[..data.len()].copy_from_slice(data);
            gcm_ctr(&key.aes, j0, &mut out[..data.len()]);
            tag = key.ghash(aad, &out[..data.len()]);
        }
        xor_into(&mut tag, &tag_mask);
        out[data.len()..].copy_from_slice(&tag[..tag_bytes]);
        Ok(out)
    } else {
        if data.len() < tag_bytes {
            return Err(operation_error("The AES-GCM ciphertext is shorter than its tag"));
        }
        let (body, given) = data.split_at(data.len() - tag_bytes);
        #[cfg(target_arch = "aarch64")]
        if let (Aes::Armv8(hw), Some(pmull)) = (&key.aes, &key.pmull) {
            let mut out = vec![0u8; body.len()];
            let mut tag = unsafe { hw.gcm_crypt_and_ghash(pmull, false, j0, aad, body, &mut out) };
            xor_into(&mut tag, &tag_mask);
            let diff = tag[..tag_bytes].iter().zip(given).fold(0u8, |acc, (a, b)| acc | (a ^ b));
            if diff != 0 {
                out.zeroize();
                return Err(operation_error("The AES-GCM authentication tag does not match"));
            }
            return Ok(out);
        }
        let mut tag = key.ghash(aad, body);
        xor_into(&mut tag, &tag_mask);
        let diff = tag[..tag_bytes].iter().zip(given).fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff != 0 {
            return Err(operation_error("The AES-GCM authentication tag does not match"));
        }
        let mut out = vec![0u8; body.len()];
        #[cfg(target_arch = "aarch64")]
        if let Aes::Armv8(hw) = &key.aes {
            unsafe { hw.gcm_ctr_xor(j0, body, &mut out) };
        } else {
            out.copy_from_slice(body);
            gcm_ctr(&key.aes, j0, &mut out);
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            out.copy_from_slice(body);
            gcm_ctr(&key.aes, j0, &mut out);
        }
        Ok(out)
    }
}

#[cfg(test)]
fn aes_gcm(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8], aad: &[u8], tag_bytes: usize) -> JsResult<Vec<u8>> {
    if iv.is_empty() {
        return Err(operation_error("The AES-GCM iv must not be empty"));
    }
    if iv.len() == 12 && tag_bytes == 16 && (key.len() == 16 || key.len() == 32) {
        let alg = if key.len() == 16 { &ring::aead::AES_128_GCM } else { &ring::aead::AES_256_GCM };
        let unbound = ring::aead::UnboundKey::new(alg, key).map_err(|_| operation_error("Invalid AES-GCM key"))?;
        return aes_gcm_ring(&ring::aead::LessSafeKey::new(unbound), encrypt, iv, data, aad);
    }
    aes_gcm_fallback(&GcmFallbackKey::new(key)?, encrypt, iv, data, aad, tag_bytes)
}

/// RFC 3394 AES Key Wrap / Unwrap over a cached `Aes` key schedule.
fn aes_kw_with(cipher: &Aes, wrap: bool, data: &[u8]) -> JsResult<Vec<u8>> {
    const IV: [u8; 8] = [0xA6; 8];
    if wrap {
        if data.len() < 16 || !data.len().is_multiple_of(8) {
            return Err(operation_error("AES-KW data must be a multiple of 8 bytes and at least 16 bytes"));
        }
        let n = data.len() / 8;
        let mut out = vec![0u8; data.len() + 8];
        out[8..].copy_from_slice(data);
        let mut a = u64::from_be_bytes(IV);
        let mut block = [0u8; 16];
        for j in 0..6usize {
            for i in 0..n {
                let off = 8 + i * 8;
                block[..8].copy_from_slice(&a.to_be_bytes());
                block[8..].copy_from_slice(&out[off..off + 8]);
                cipher.encrypt(&mut block);
                let t = (n * j + i + 1) as u64;
                a = u64::from_be_bytes(block[..8].try_into().expect("8 bytes")) ^ t;
                out[off..off + 8].copy_from_slice(&block[8..]);
            }
        }
        out[..8].copy_from_slice(&a.to_be_bytes());
        Ok(out)
    } else {
        if data.len() < 24 || !data.len().is_multiple_of(8) {
            return Err(operation_error("The data cannot be unwrapped with AES-KW"));
        }
        let n = data.len() / 8 - 1;
        let mut a = u64::from_be_bytes(data[..8].try_into().expect("8 bytes"));
        let mut out = data[8..].to_vec();
        let mut block = [0u8; 16];
        for j in (0..6usize).rev() {
            for i in (0..n).rev() {
                let off = i * 8;
                let t = (n * j + i + 1) as u64;
                block[..8].copy_from_slice(&(a ^ t).to_be_bytes());
                block[8..].copy_from_slice(&out[off..off + 8]);
                cipher.decrypt(&mut block);
                a = u64::from_be_bytes(block[..8].try_into().expect("8 bytes"));
                out[off..off + 8].copy_from_slice(&block[8..]);
            }
        }
        let expected = u64::from_be_bytes(IV);
        if a != expected {
            return Err(operation_error("The data cannot be unwrapped with AES-KW"));
        }
        Ok(out)
    }
}

// ----- HMAC and key derivation ---------------------------------------------

enum HmacKey {
    #[cfg(target_arch = "aarch64")]
    Sha1Hw(aes_armv8::HmacSha1Key),
    Ring(ring::hmac::Key),
}

impl HmacKey {
    fn new(hash: Hash, key: &[u8]) -> Self {
        #[cfg(target_arch = "aarch64")]
        if hash == Hash::Sha1 {
            if let Some(hw) = aes_armv8::HmacSha1Key::new(key) {
                return Self::Sha1Hw(hw);
            }
        }
        Self::Ring(ring::hmac::Key::new(hash.ring_hmac_alg(), key))
    }
}

fn hmac_sign_cached(key: &HmacKey, data: &[u8]) -> Vec<u8> {
    match key {
        #[cfg(target_arch = "aarch64")]
        HmacKey::Sha1Hw(k) => k.sign(data).to_vec(),
        HmacKey::Ring(k) => ring::hmac::sign(k, data).as_ref().to_vec(),
    }
}

fn hmac_verify_cached(key: &HmacKey, data: &[u8], signature: &[u8]) -> bool {
    match key {
        #[cfg(target_arch = "aarch64")]
        HmacKey::Sha1Hw(k) => k.verify(data, signature),
        HmacKey::Ring(k) => ring::hmac::verify(k, data, signature).is_ok(),
    }
}

fn pbkdf2(hash: Hash, password: &[u8], salt: &[u8], iterations: u32, bytes: usize) -> JsResult<Vec<u8>> {
    let Some(iters) = std::num::NonZeroU32::new(iterations) else {
        return Err(operation_error("The PBKDF2 iterations must not be zero"));
    };
    let mut out = vec![0u8; bytes];
    if bytes > 0 {
        #[cfg(target_arch = "aarch64")]
        if hash == Hash::Sha1 && aes_armv8::pbkdf2_hmac_sha1(password, salt, iterations, &mut out) {
            return Ok(out);
        }
        let alg = match hash {
            Hash::Sha1 => ring::pbkdf2::PBKDF2_HMAC_SHA1,
            Hash::Sha256 => ring::pbkdf2::PBKDF2_HMAC_SHA256,
            Hash::Sha384 => ring::pbkdf2::PBKDF2_HMAC_SHA384,
            Hash::Sha512 => ring::pbkdf2::PBKDF2_HMAC_SHA512,
        };
        ring::pbkdf2::derive(alg, iters, salt, password, &mut out);
    }
    Ok(out)
}

struct HkdfLen(usize);
impl ring::hkdf::KeyType for HkdfLen {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf(hash: Hash, ikm: &[u8], salt: &[u8], info: &[u8], bytes: usize) -> JsResult<Vec<u8>> {
    let salt = ring::hkdf::Salt::new(hash.ring_hkdf_alg(), salt);
    let prk = salt.extract(ikm);
    let mut out = vec![0u8; bytes];
    if bytes > 0 {
        let info_slices = [info];
        prk.expand(&info_slices, HkdfLen(bytes))
            .map_err(|_| operation_error("The HKDF length is too large for the hash"))?
            .fill(&mut out)
            .map_err(|_| operation_error("The HKDF length is too large for the hash"))?;
    }
    Ok(out)
}

// ----- Elliptic curves (NIST) ---------------------------------------------

/// The NIST curve operations over SPKI (public) and PKCS #8 (private) DER.
macro_rules! nist_curve {
    ($m:ident, $c:ident) => {
        mod $m {
            use super::{data_error, operation_error};
            use crypto_bigint::zeroize::Zeroizing;
            use pyro_js::{JsError, JsResult};
            use $c::ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier};
            use $c::ecdsa::{Signature, SigningKey, VerifyingKey};
            use $c::elliptic_curve::sec1::{FromSec1Point, ToSec1Point};
            use $c::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey};
            use $c::{AffinePoint, FieldBytes, PublicKey, Sec1Point, SecretKey};

            pub(super) const FIELD: usize = std::mem::size_of::<FieldBytes>();

            fn spki(key: &PublicKey) -> JsResult<Vec<u8>> {
                Ok(key.to_public_key_der().map_err(|_| operation_error("cannot encode the key"))?.as_bytes().to_vec())
            }
            fn pkcs8(key: &SecretKey) -> JsResult<Vec<u8>> {
                Ok(key.to_pkcs8_der().map_err(|_| operation_error("cannot encode the key"))?.as_bytes().to_vec())
            }
            fn secret(der: &[u8]) -> JsResult<SecretKey> {
                SecretKey::from_pkcs8_der(der).map_err(|_| data_error("Invalid EC private key"))
            }
            fn public(der: &[u8]) -> JsResult<PublicKey> {
                PublicKey::from_public_key_der(der).map_err(|_| data_error("Invalid EC public key"))
            }
            pub(super) fn import_pkcs8(der: &[u8]) -> JsResult<Vec<u8>> {
                pkcs8(&secret(der)?)
            }
            pub(super) fn import_spki(der: &[u8]) -> JsResult<Vec<u8>> {
                spki(&public(der)?)
            }
            pub(super) fn import_raw(point: &[u8]) -> JsResult<Vec<u8>> {
                spki(&PublicKey::from_sec1_bytes(point).map_err(|_| data_error("Invalid EC point"))?)
            }
            fn from_xy(x: &[u8], y: &[u8]) -> JsResult<PublicKey> {
                if x.len() != FIELD || y.len() != FIELD {
                    return Err(data_error("The JWK x and y members have the wrong length for the curve"));
                }
                let point = Sec1Point::from_affine_coordinates(FieldBytes::from_slice(x), FieldBytes::from_slice(y), false);
                Option::<AffinePoint>::from(AffinePoint::from_sec1_point(&point))
                    .and_then(|p| PublicKey::from_affine(p).ok())
                    .ok_or_else(|| data_error("The JWK point is not on the curve"))
            }
            pub(super) fn import_jwk_public(x: &[u8], y: &[u8]) -> JsResult<Vec<u8>> {
                spki(&from_xy(x, y)?)
            }
            pub(super) fn import_jwk_private(d: &[u8], x: &[u8], y: &[u8]) -> JsResult<Vec<u8>> {
                if d.len() != FIELD {
                    return Err(data_error("The JWK d member has the wrong length for the curve"));
                }
                let key = SecretKey::from_slice(d).map_err(|_| data_error("Invalid EC private key"))?;
                if key.public_key() != from_xy(x, y)? {
                    return Err(data_error("The JWK d member does not match x and y"));
                }
                pkcs8(&key)
            }
            pub(super) fn raw(spki: &[u8]) -> JsResult<Vec<u8>> {
                Ok(public(spki)?.to_sec1_point(false).as_bytes().to_vec())
            }
            fn xy(key: &PublicKey) -> (Vec<u8>, Vec<u8>) {
                let point = key.to_sec1_point(false);
                (point.x().expect("affine").to_vec(), point.y().expect("uncompressed").to_vec())
            }
            pub(super) fn jwk_public(spki: &[u8]) -> JsResult<(Vec<u8>, Vec<u8>)> {
                Ok(xy(&public(spki)?))
            }
            pub(super) fn jwk_private(der: &[u8]) -> JsResult<(Vec<u8>, Vec<u8>, Vec<u8>)> {
                let key = secret(der)?;
                let (x, y) = xy(&key.public_key());
                Ok((key.to_bytes().to_vec(), x, y))
            }
            pub(super) fn public_of(der: &[u8]) -> JsResult<Vec<u8>> {
                spki(&secret(der)?.public_key())
            }
            pub(super) fn generate() -> JsResult<(Vec<u8>, Vec<u8>)> {
                if FIELD == 32 || FIELD == 48 {
                    let alg = if FIELD == 32 {
                        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING
                    } else {
                        &ring::signature::ECDSA_P384_SHA384_FIXED_SIGNING
                    };
                    let rng = ring::rand::SystemRandom::new();
                    if let Ok(doc) = ring::signature::EcdsaKeyPair::generate_pkcs8(alg, &rng) {
                        if let Ok(kp) = ring::signature::EcdsaKeyPair::from_pkcs8(alg, doc.as_ref(), &rng) {
                            use ring::signature::KeyPair as _;
                            let pub_uncompressed = kp.public_key().as_ref();
                            let spki_hdr: &[u8] = if FIELD == 32 {
                                &[
                                    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01,
                                    0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
                                ]
                            } else {
                                &[
                                    0x30, 0x76, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01,
                                    0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22, 0x03, 0x62, 0x00,
                                ]
                            };
                            let mut spki_der = Vec::with_capacity(spki_hdr.len() + pub_uncompressed.len());
                            spki_der.extend_from_slice(spki_hdr);
                            spki_der.extend_from_slice(pub_uncompressed);
                            return Ok((doc.as_ref().to_vec(), spki_der));
                        }
                    }
                }
                let key = SecretKey::random(&mut rand_core::UnwrapErr(crate::rsa::OsRng::new()));
                Ok((pkcs8(&key)?, spki(&key.public_key())?))
            }
            pub(super) fn parse_signing(der: &[u8]) -> JsResult<SigningKey> {
                SigningKey::from_bytes(&secret(der)?.to_bytes()).map_err(|_| data_error("Invalid EC private key"))
            }
            #[allow(dead_code)]
            pub(super) fn raw_private_and_public(der: &[u8]) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
                let sk = secret(der)?;
                let pub_bytes = sk.public_key().to_sec1_point(false).as_bytes().to_vec();
                Ok((Zeroizing::new(sk.to_bytes().to_vec()), pub_bytes))
            }
            #[allow(dead_code)]
            pub(super) fn raw_public_uncompressed(spki: &[u8]) -> JsResult<Vec<u8>> {
                Ok(public(spki)?.to_sec1_point(false).as_bytes().to_vec())
            }
            pub(super) fn sign_cached(key: &SigningKey, prehash: &[u8]) -> JsResult<Vec<u8>> {
                let signature: Signature =
                    key.sign_prehash(prehash).map_err(|e: $c::ecdsa::Error| JsError::dom("OperationError", e.to_string()))?;
                Ok(signature.to_bytes().to_vec())
            }
            pub(super) fn parse_verifying(spki: &[u8]) -> JsResult<VerifyingKey> {
                VerifyingKey::from_sec1_bytes(public(spki)?.to_sec1_point(false).as_bytes())
                    .map_err(|_| data_error("Invalid EC public key"))
            }
            pub(super) fn verify_cached(key: &VerifyingKey, prehash: &[u8], signature: &[u8]) -> bool {
                let Ok(signature) = Signature::from_slice(signature) else { return false };
                key.verify_prehash(prehash, &signature).is_ok()
            }
            pub(super) fn parse_secret(der: &[u8]) -> JsResult<SecretKey> {
                secret(der)
            }
            pub(super) fn parse_public(spki: &[u8]) -> JsResult<PublicKey> {
                public(spki)
            }
            pub(super) fn derive_cached(priv_key: &SecretKey, pub_key: &PublicKey) -> Vec<u8> {
                $c::ecdh::diffie_hellman(priv_key.to_nonzero_scalar(), pub_key.as_affine()).raw_secret_bytes().to_vec()
            }
            /// `prehash` is the message digest, left-padded to the field size
            /// when shorter (its integer value is what ECDSA signs).
            #[cfg_attr(not(test), allow(dead_code))]
            pub(super) fn sign(der: &[u8], prehash: &[u8]) -> JsResult<Vec<u8>> {
                sign_cached(&parse_signing(der)?, prehash)
            }
            #[cfg(test)]
            pub(super) fn verify(spki: &[u8], prehash: &[u8], signature: &[u8]) -> JsResult<bool> {
                Ok(verify_cached(&parse_verifying(spki)?, prehash, signature))
            }
            #[cfg(test)]
            pub(super) fn derive(der: &[u8], spki: &[u8]) -> JsResult<Vec<u8>> {
                Ok(derive_cached(&secret(der)?, &public(spki)?))
            }
        }
    };
}

nist_curve!(p256_ops, p256);
nist_curve!(p384_ops, p384);
nist_curve!(p521_ops, p521);

/// Dispatches `$f` to the curve named by `$curve`.
macro_rules! on_curve {
    ($curve:expr, $f:ident($($a:expr),*)) => {
        match $curve {
            "P-256" => p256_ops::$f($($a),*),
            "P-384" => p384_ops::$f($($a),*),
            "P-521" => p521_ops::$f($($a),*),
            other => Err(JsError::dom("NotSupportedError", format!("Unsupported curve '{other}'"))),
        }
    };
}

fn field_size(curve: &str) -> usize {
    match curve {
        "P-384" => p384_ops::FIELD,
        "P-521" => p521_ops::FIELD,
        _ => p256_ops::FIELD,
    }
}

/// The ECDSA input for `data`: its digest, left-padded with zeros to the
/// field size when shorter (the same integer, which is what ECDSA signs).
fn ecdsa_prehash(curve: &str, hash: Hash, data: &[u8]) -> Vec<u8> {
    let digest = hash.digest(data);
    let field = field_size(curve);
    if digest.len() >= field {
        return digest;
    }
    let mut padded = vec![0u8; field - digest.len()];
    padded.extend_from_slice(&digest);
    padded
}

// ----- Ed25519 / Ed448 / X25519 / X448 -------------------------------------

use p256::pkcs8::der::Decode as _;
use p256::pkcs8::ObjectIdentifier;

const OID_X25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.110");
const OID_X448: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.111");
const OID_ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
const OID_ED448: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.113");

fn okp_oid(kind: &str) -> ObjectIdentifier {
    match kind {
        "Ed25519" => OID_ED25519,
        "Ed448" => OID_ED448,
        "X25519" => OID_X25519,
        _ => OID_X448,
    }
}

fn okp_oid_last(kind: &str) -> u8 {
    match kind {
        "X25519" => 0x6e,
        "X448" => 0x6f,
        "Ed25519" => 0x70,
        _ => 0x71,
    }
}

fn okp_len(kind: &str) -> usize {
    match kind {
        "Ed448" => 57,
        "X448" => 56,
        _ => 32,
    }
}

/// RFC 8410 SPKI of an OKP public key.
fn okp_spki(kind: &str, public: &[u8]) -> Vec<u8> {
    let last = okp_oid_last(kind);
    let len = public.len() as u8;
    let mut out = vec![0x30, len + 10, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, last, 0x03, len + 1, 0x00];
    out.extend_from_slice(public);
    out
}

/// RFC 8410 PKCS #8 (version 1, no public key) of an OKP private key.
fn okp_pkcs8(kind: &str, private: &[u8]) -> Vec<u8> {
    let last = okp_oid_last(kind);
    let len = private.len() as u8;
    let mut out = vec![0x30, len + 14, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, last, 0x04, len + 2, 0x04, len];
    out.extend_from_slice(private);
    out
}

fn okp_import_pkcs8(kind: &str, der: &[u8]) -> JsResult<Vec<u8>> {
    let info = p256::pkcs8::PrivateKeyInfoRef::from_der(der).map_err(|_| data_error("Invalid PKCS #8 key data"))?;
    if info.algorithm.oid != okp_oid(kind) || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {kind} key")));
    }
    // CurvePrivateKey ::= OCTET STRING
    let key = <&p256::pkcs8::der::asn1::OctetStringRef>::from_der(info.private_key.as_bytes())
        .map_err(|_| data_error("Invalid PKCS #8 key data"))?;
    let key = key.as_bytes();
    if key.len() != okp_len(kind) {
        return Err(data_error("Invalid private key length"));
    }
    Ok(key.to_vec())
}

fn okp_import_spki(kind: &str, der: &[u8]) -> JsResult<Vec<u8>> {
    let info =
        p256::pkcs8::spki::SubjectPublicKeyInfoRef::from_der(der).map_err(|_| data_error("Invalid SPKI key data"))?;
    if info.algorithm.oid != okp_oid(kind) || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {kind} key")));
    }
    let key = info.subject_public_key.as_bytes().ok_or_else(|| data_error("Invalid SPKI key data"))?;
    okp_check_public(kind, key)?;
    Ok(key.to_vec())
}

/// Only the length: as in Chromium, any key of the expected byte length imports, and a point that does
/// not decode (or has small order) fails at verification or derivation instead.
fn okp_check_public(kind: &str, key: &[u8]) -> JsResult<()> {
    if key.len() != okp_len(kind) {
        return Err(data_error("Invalid public key length"));
    }
    Ok(())
}

fn okp_public_of(kind: &str, private: &[u8]) -> JsResult<Vec<u8>> {
    match kind {
        "Ed25519" => {
            use ring::signature::KeyPair as _;
            let bytes: [u8; 32] = private.try_into().map_err(|_| data_error("Invalid private key length"))?;
            let kp = ring::signature::Ed25519KeyPair::from_seed_unchecked(&bytes)
                .map_err(|_| data_error("Invalid Ed25519 private key"))?;
            Ok(kp.public_key().as_ref().to_vec())
        }
        "X25519" => {
            let bytes: [u8; 32] = private.try_into().map_err(|_| data_error("Invalid private key length"))?;
            Ok(x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(bytes)).to_bytes().to_vec())
        }
        "Ed448" => curve448::ed448_public_of(private),
        _ => curve448::x448_public_of(private),
    }
}

// ----- RSA (rsa.rs) -------------------------------------------------------

/// A new RSA key pair for an RTCPeerConnection certificate (rtc.rs): the private key as PKCS #8 and the
/// public key as SPKI DER, public exponent 65537.
pub fn rsa_certificate_key(bits: u32) -> JsResult<(Vec<u8>, Vec<u8>)> {
    let key = rsa::PrivateKey::generate(bits, &[1, 0, 1])?;
    Ok((key.to_pkcs8()?, key.public().to_spki()?))
}

/// RSASSA-PKCS1-v1_5 with SHA-256 over `data` by a PKCS #8 key (the signature of that certificate).
pub fn rsa_certificate_sign(pkcs8: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    rsa::sign("PKCS1", Hash::Sha256, 0, &rsa_private(pkcs8)?, data)
}

fn rsa_private(der: &[u8]) -> JsResult<RsaPrivateKey> {
    RsaPrivateKey::from_pkcs8(der)
}

fn rsa_public(der: &[u8]) -> JsResult<RsaPublicKey> {
    RsaPublicKey::from_spki(der)
}

// ----- The natives object --------------------------------------------------

/// An `importKey` result for subtle.js: `[type, key material, modulusLength,
/// publicExponent]`, the last two for RSA only. The material is a wrapper; the public exponent is public data, a
/// Uint8Array the realm made.
fn imported<'s>(s: &Scope<'s>, private: bool, material: &[u8], rsa: Option<&RsaPublicKey>) -> JsResult<Value<'s>> {
    let mut items = vec![s.string(if private { "private" } else { "public" }), key_handle(s, material.to_vec())?];
    if let Some(key) = rsa {
        items.push(s.number(key.bits() as f64));
        items.push((host().uint8_array)(s, &key.e_bytes())?);
    }
    Ok(s.array(&items)?.value())
}

fn strings<'s>(s: &Scope<'s>, parts: &[&[u8]]) -> JsResult<Value<'s>> {
    let items: Vec<Value<'s>> = parts.iter().map(|p| s.string(&b64(p))).collect();
    Ok(s.array(&items)?.value())
}

/// JWK members as subtle.js passes them: an array of strings (the page's) or key material wrappers (an unwrapped
/// key's members) or undefined.
fn jwk_parts(s: &Scope<'_>, v: Value<'_>, count: u32) -> JsResult<Vec<Option<Vec<u8>>>> {
    let array = v.as_object().ok_or_else(|| JsError::Type("expected JWK members".into()))?;
    (0..count)
        .map(|i| {
            let item = array.get_index(i)?;
            if item.is_undefined() {
                Ok(None)
            } else if let Some(key) = s.unwrap::<KeyHandle>(item) {
                unb64(&String::from_utf8_lossy(&key.bytes)).map(Some)
            } else {
                unb64(&str_arg(item)?).map(Some)
            }
        })
        .collect()
}

fn required(part: &Option<Vec<u8>>, name: &str) -> JsResult<Vec<u8>> {
    part.clone().ok_or_else(|| data_error(format!("The JWK '{name}' member is missing")))
}

/// `importAsym(kind, curve, format, data)`: kind is "EC", "RSA", "Ed25519",
/// "X25519" or "KEM" (ML-KEM and the hybrid KEMs; `curve` is the algorithm name);
/// for "jwk", `data` is the member strings ([d, x, y] for EC, [d, x] for OKP,
/// [pub, priv] for the KEMs, [n, e, d, p, q, dp, dq, qi] for RSA).
fn import_asym<'s>(s: &Scope<'s>, kind: &str, curve: &str, format: &str, data: Value<'s>) -> JsResult<Value<'s>> {
    match (kind, format) {
        ("EC", "pkcs8") => imported(s, true, &on_curve!(curve, import_pkcs8(&bytes_or_key(s, data)?))?, None),
        ("EC", "spki") => imported(s, false, &on_curve!(curve, import_spki(&bytes_or_key(s, data)?))?, None),
        ("EC", "raw") => imported(s, false, &on_curve!(curve, import_raw(&bytes_or_key(s, data)?))?, None),
        ("EC", "jwk") => {
            let parts = jwk_parts(s, data, 3)?;
            let x = required(&parts[1], "x")?;
            let y = required(&parts[2], "y")?;
            match &parts[0] {
                Some(d) => imported(s, true, &on_curve!(curve, import_jwk_private(d, &x, &y))?, None),
                None => imported(s, false, &on_curve!(curve, import_jwk_public(&x, &y))?, None),
            }
        }
        ("Ed25519" | "Ed448" | "X25519" | "X448", "pkcs8") => {
            imported(s, true, &okp_import_pkcs8(kind, &bytes_or_key(s, data)?)?, None)
        }
        ("Ed25519" | "Ed448" | "X25519" | "X448", "spki") => {
            imported(s, false, &okp_import_spki(kind, &bytes_or_key(s, data)?)?, None)
        }
        ("Ed25519" | "Ed448" | "X25519" | "X448", "raw") => {
            let key = bytes_or_key(s, data)?;
            okp_check_public(kind, &key)?;
            imported(s, false, &key, None)
        }
        ("Ed25519" | "Ed448" | "X25519" | "X448", "jwk") => {
            let parts = jwk_parts(s, data, 2)?;
            let x = required(&parts[1], "x")?;
            okp_check_public(kind, &x)?;
            match &parts[0] {
                Some(d) => {
                    if d.len() != okp_len(kind) || okp_public_of(kind, d)? != x {
                        return Err(data_error("The JWK d member does not match x"));
                    }
                    imported(s, true, d, None)
                }
                None => imported(s, false, &x, None),
            }
        }
        // The AKP JWK: `data` is `[pub, priv]`. A private key's `pub` must be the one its seed generates.
        ("KEM", "jwk") => {
            let parts = jwk_parts(s, data, 2)?;
            let public = required(&parts[0], "pub")?;
            match &parts[1] {
                Some(seed) => {
                    let seed = kem_import_seed(curve, seed)?;
                    if kem_public_of(curve, &seed)? != public {
                        return Err(data_error("The JWK pub member does not match priv"));
                    }
                    imported(s, true, &seed, None)
                }
                None => {
                    kem_check_public(curve, &public)?;
                    imported(s, false, &public, None)
                }
            }
        }
        ("KEM", _) => {
            let (private, material) = kem_import(curve, format, &bytes_or_key(s, data)?)?;
            imported(s, private, &material, None)
        }
        ("ML-DSA", "jwk") => {
            let parts = jwk_parts(s, data, 2)?;
            let public = required(&parts[0], "pub")?;
            match &parts[1] {
                Some(seed) => {
                    let seed = mldsa::import_seed(seed)?;
                    if mldsa::public_of(curve, &seed)? != public {
                        return Err(data_error("The JWK pub member does not match priv"));
                    }
                    imported(s, true, &seed, None)
                }
                None => {
                    mldsa::check_public(curve, &public)?;
                    imported(s, false, &public, None)
                }
            }
        }
        ("ML-DSA", "raw-public") => {
            let bytes = bytes_or_key(s, data)?;
            mldsa::check_public(curve, &bytes)?;
            imported(s, false, &bytes, None)
        }
        ("ML-DSA", "raw-seed") => imported(s, true, &mldsa::import_seed(&bytes_or_key(s, data)?)?, None),
        ("ML-DSA", "spki") => imported(s, false, &mldsa::import_spki(curve, &bytes_or_key(s, data)?)?, None),
        ("ML-DSA", "pkcs8") => imported(s, true, &mldsa::import_pkcs8(curve, &bytes_or_key(s, data)?)?, None),
        ("RSA", "pkcs8") => {
            let key = rsa_private(&bytes_or_key(s, data)?)?;
            imported(s, true, &key.to_pkcs8()?, Some(key.public()))
        }
        ("RSA", "spki") => {
            let key = rsa_public(&bytes_or_key(s, data)?)?;
            imported(s, false, &key.to_spki()?, Some(&key))
        }
        ("RSA", "jwk") => {
            let p = jwk_parts(s, data, 8)?;
            let n = required(&p[0], "n")?;
            let e = required(&p[1], "e")?;
            match &p[2] {
                None => {
                    let key = RsaPublicKey::from_components(&n, &e)?;
                    imported(s, false, &key.to_spki()?, Some(&key))
                }
                Some(d) => {
                    let names = ["p", "q", "dp", "dq", "qi"];
                    let crt: Vec<Vec<u8>> = (0..5).map(|i| required(&p[3 + i], names[i])).collect::<JsResult<_>>()?;
                    let key =
                        RsaPrivateKey::from_components(&n, &e, d, &crt[0], &crt[1], Some([&crt[2], &crt[3], &crt[4]]))?;
                    imported(s, true, &key.to_pkcs8()?, Some(key.public()))
                }
            }
        }
        _ => Err(JsError::dom("NotSupportedError", format!("Unsupported key format '{format}'"))),
    }
}

/// `exportAsym(kind, curve, type, format, material)`: bytes, or for "jwk"
/// the base64url member strings in `import_asym`'s order.
fn export_asym<'s>(
    s: &Scope<'s>,
    kind: &str,
    curve: &str,
    private: bool,
    format: &str,
    material: &[u8],
) -> JsResult<Value<'s>> {
    match (kind, format, private) {
        (_, "spki", false) | (_, "pkcs8", true) if kind == "EC" || kind == "RSA" => buffer(s, material),
        ("EC", "raw", false) => buffer(s, &on_curve!(curve, raw(material))?),
        ("EC", "jwk", false) => {
            let (x, y) = on_curve!(curve, jwk_public(material))?;
            strings(s, &[&x, &y])
        }
        ("EC", "jwk", true) => {
            let (d, x, y) = on_curve!(curve, jwk_private(material))?;
            strings(s, &[&d, &x, &y])
        }
        ("Ed25519" | "Ed448" | "X25519" | "X448", "raw", false) => buffer(s, material),
        ("Ed25519" | "Ed448" | "X25519" | "X448", "spki", false) => buffer(s, &okp_spki(kind, material)),
        ("Ed25519" | "Ed448" | "X25519" | "X448", "pkcs8", true) => buffer(s, &okp_pkcs8(kind, material)),
        ("Ed25519" | "Ed448" | "X25519" | "X448", "jwk", false) => strings(s, &[material]),
        ("Ed25519" | "Ed448" | "X25519" | "X448", "jwk", true) => strings(s, &[material, &okp_public_of(kind, material)?]),
        // The AKP JWK members `[pub, priv]` (`priv`, the seed, only for a private key).
        ("KEM", "jwk", false) => strings(s, &[material]),
        ("KEM", "jwk", true) => strings(s, &[&kem_public_of(curve, material)?, material]),
        ("KEM", "spki", false) if mlkem::is_ml_kem(curve) => buffer(s, &mlkem::spki(curve, material)?),
        ("KEM", "pkcs8", true) if mlkem::is_ml_kem(curve) => buffer(s, &mlkem::pkcs8(curve, material)?),
        ("KEM", "raw-public", false) | ("KEM", "raw-seed", true) => buffer(s, material),
        ("ML-DSA", "jwk", false) => strings(s, &[material]),
        ("ML-DSA", "jwk", true) => strings(s, &[&mldsa::public_of(curve, material)?, material]),
        ("ML-DSA", "spki", false) => buffer(s, &mldsa::spki(curve, material)?),
        ("ML-DSA", "pkcs8", true) => buffer(s, &mldsa::pkcs8(curve, material)?),
        ("ML-DSA", "raw-public", false) | ("ML-DSA", "raw-seed", true) => buffer(s, material),
        ("RSA", "jwk", false) => {
            let key = rsa_public(material)?;
            strings(s, &[&key.n_bytes(), &key.e_bytes()])
        }
        ("RSA", "jwk", true) => {
            let parts = rsa_private(material)?.components();
            let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
            strings(s, &parts)
        }
        _ => Err(JsError::dom("InvalidAccessError", format!("The key cannot be exported as '{format}'"))),
    }
}

/// `generateAsym(kind, curve, modulusLength, publicExponent)`:
/// `[private key material, public key material]`, wrappers.
fn generate_asym<'s>(s: &Scope<'s>, kind: &str, curve: &str, bits: u32, exponent: &[u8]) -> JsResult<Value<'s>> {
    let (private, public) = match kind {
        "EC" => on_curve!(curve, generate())?,
        "Ed25519" | "Ed448" | "X25519" | "X448" => {
            let mut seed = vec![0u8; okp_len(kind)];
            getrandom::fill(&mut seed).map_err(|e| operation_error(e.to_string()))?;
            let public = okp_public_of(kind, &seed)?;
            (seed, public)
        }
        "KEM" => {
            let seed = if hybrid::is_hybrid(curve) { hybrid::random_seed()? } else { mlkem::random_seed()? };
            let public = kem_public_of(curve, &seed)?;
            (seed.to_vec(), public)
        }
        "ML-DSA" => {
            let seed = mldsa::random_seed()?;
            let public = mldsa::public_of(curve, &seed)?;
            (seed.to_vec(), public)
        }
        "RSA" => {
            let key = RsaPrivateKey::generate(bits, exponent)?;
            (key.to_pkcs8()?, key.public().to_spki()?)
        }
        _ => return Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    };
    Ok(s.array(&[key_handle(s, private)?, key_handle(s, public)?])?.value())
}

/// RSA-OAEP: encrypt with an SPKI key or decrypt with a PKCS #8 key.
#[cfg(test)]
fn rsa_oaep(encrypt: bool, hash: Hash, label: &[u8], der: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    if encrypt {
        rsa::oaep_encrypt(hash, label, &rsa_public(der)?, data)
    } else {
        rsa::oaep_decrypt(hash, label, &rsa_private(der)?, data)
    }
}

#[cfg(test)]
fn sign_asym(kind: &str, curve: &str, hash: Hash, salt: usize, der: &[u8], data: &[u8], context: &[u8]) -> JsResult<Vec<u8>> {
    match kind {
        "EC" => on_curve!(curve, sign(der, &ecdsa_prehash(curve, hash, data))),
        "Ed25519" => {
            use ed25519_dalek::Signer;
            let seed: [u8; 32] = der.try_into().map_err(|_| data_error("Invalid Ed25519 private key"))?;
            Ok(ed25519_dalek::SigningKey::from_bytes(&seed).sign(data).to_bytes().to_vec())
        }
        "Ed448" => curve448::ed448_sign(der, data, context),
        "ML-DSA" => mldsa::sign(curve, der, data, context),
        "PKCS1" | "PSS" => rsa::sign(kind, hash, salt, &rsa_private(der)?, data),
        _ => Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    }
}

#[cfg(test)]
fn verify_asym(
    kind: &str,
    curve: &str,
    hash: Hash,
    salt: usize,
    der: &[u8],
    signature: &[u8],
    data: &[u8],
    context: &[u8],
) -> JsResult<bool> {
    match kind {
        "EC" => on_curve!(curve, verify(der, &ecdsa_prehash(curve, hash, data), signature)),
        "Ed25519" => {
            let public: [u8; 32] = der.try_into().map_err(|_| data_error("Invalid Ed25519 public key"))?;
            let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&public) else { return Ok(false) };
            let Ok(signature) = ed25519_dalek::Signature::from_slice(signature) else { return Ok(false) };
            // Strict: small-order keys and R values do not verify, as in Chromium.
            Ok(key.verify_strict(data, &signature).is_ok())
        }
        "Ed448" => curve448::ed448_verify(der, signature, data, context),
        "ML-DSA" => mldsa::verify(curve, der, signature, data, context),
        "PKCS1" | "PSS" => Ok(rsa::verify(kind, hash, salt, &rsa_public(der)?, signature, data)),
        _ => Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    }
}

#[cfg(test)]
fn derive_asym(kind: &str, curve: &str, private: &[u8], public: &[u8]) -> JsResult<Vec<u8>> {
    match kind {
        "EC" => on_curve!(curve, derive(private, public)),
        "X25519" => {
            let secret: [u8; 32] = private.try_into().map_err(|_| data_error("Invalid X25519 private key"))?;
            let peer: [u8; 32] = public.try_into().map_err(|_| data_error("Invalid X25519 public key"))?;
            let shared = x25519_dalek::StaticSecret::from(secret).diffie_hellman(&x25519_dalek::PublicKey::from(peer));
            if !shared.was_contributory() {
                return Err(operation_error("The X25519 shared secret is all zeros"));
            }
            Ok(shared.as_bytes().to_vec())
        }
        "X448" => curve448::x448_derive(private, public),
        _ => Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    }
}

// ----- KEMs: ML-KEM (mlkem.rs) and the hybrid KEMs (hybrid.rs), told apart by algorithm name -------------

/// The encapsulation key of a private key's seed.
fn kem_public_of(name: &str, seed: &[u8]) -> JsResult<Vec<u8>> {
    if hybrid::is_hybrid(name) {
        hybrid::public_of(name, seed)
    } else {
        mlkem::public_of(name, seed)
    }
}

/// The import checks on an encapsulation key (its length; ML-KEM also its coefficient range).
fn kem_check_public(name: &str, public: &[u8]) -> JsResult<()> {
    if hybrid::is_hybrid(name) {
        hybrid::check_public(name, public)
    } else {
        mlkem::check_public(name, public)
    }
}

fn kem_import_seed(name: &str, seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    if hybrid::is_hybrid(name) {
        let seed = hybrid::import_seed(seed)?;
        // DeriveKeyPair can fail (rejection sampling): an OperationError at import, as the spec says.
        hybrid::public_of(name, &seed)?;
        Ok(seed)
    } else {
        mlkem::import_seed(seed)
    }
}

/// The material of a KEM key from non-JWK import data: `(is private, bytes)`. The hybrid KEMs have
/// only the raw formats (subtle.js refuses the others first).
fn kem_import(name: &str, format: &str, data: &[u8]) -> JsResult<(bool, Zeroizing<Vec<u8>>)> {
    Ok(match format {
        "raw-public" => {
            kem_check_public(name, data)?;
            (false, Zeroizing::new(data.to_vec()))
        }
        "raw-seed" => (true, kem_import_seed(name, data)?),
        "spki" if mlkem::is_ml_kem(name) => (false, Zeroizing::new(mlkem::import_spki(name, data)?)),
        "pkcs8" if mlkem::is_ml_kem(name) => (true, mlkem::import_pkcs8(name, data)?),
        _ => return Err(JsError::dom("NotSupportedError", format!("Unsupported key format '{format}'"))),
    })
}

fn u32_arg(v: Value<'_>) -> JsResult<u32> {
    let n = v.to_number()?;
    Ok(if n.is_finite() && n > 0.0 { n.min(u32::MAX as f64) as u32 } else { 0 })
}

pub fn public_material(kind: &str, curve: &str, material: &[u8]) -> JsResult<Vec<u8>> {
    match kind {
        "EC" => on_curve!(curve, public_of(material)),
        "RSA" => rsa_private(material)?.public().to_spki(),
        "KEM" => kem_public_of(curve, material),
        "ML-DSA" => mldsa::public_of(curve, material),
        "Ed25519" | "Ed448" | "X25519" | "X448" => okp_public_of(kind, material),
        _ => Err(operation_error("Unsupported public key type")),
    }
}

/// The object subtle.js receives: one function per primitive.
pub fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let n = s.object();
    macro_rules! native {
        ($name:literal, |$s:ident, $a:ident| $body:expr) => {
            n.set($name, s.function($name, |$s, _this, $a| $body)?.value())?;
        };
    }
    // ----- key material: made and read natively; see KeyHandle ------------------------------------
    // randomKey(bytes) -> key material of that many random bytes.
    native!("randomKey", |s, a| {
        let mut bytes = vec![0u8; u32_arg(a.get(0))? as usize];
        getrandom::fill(&mut bytes).map_err(|e| operation_error(e.to_string()))?;
        key_handle(s, bytes)
    });
    // keyFromBase64(text) -> key material of a JWK member's bytes (DataError when it is not base64url).
    // (An unwrapped key's member is key material holding the member's text.)
    native!("keyFromBase64", |s, a| {
        let text = match s.unwrap::<KeyHandle>(a.get(0)) {
            Some(held) => String::from_utf8_lossy(&held.bytes).into_owned(),
            None => str_arg(a.get(0))?,
        };
        key_handle(s, unb64_forgiving(&text)?)
    });
    native!("isKey", |s, a| Ok(s.boolean(s.unwrap::<KeyHandle>(a.get(0)).is_some())));
    // keyFromUint8Array(view) -> key material over a Uint8Array's bytes (a key restored from a clone, or the page's
    // key data copied by subtle.js), else a DataCloneError.
    native!("keyFromUint8Array", |s, a| key_from_uint8_array(s, a.get(0)));
    native!("keyLength", |s, a| Ok(s.number(key_bytes(s, a.get(0))?.len() as f64)));
    // reveal(key, bits?) -> an ArrayBuffer of the key's bytes (the first `bits` bits when given). Called for an
    // extractable key and for the bits of a derivation the caller asked for.
    native!("reveal", |s, a| buffer(s, &truncated(&key_bytes(s, a.get(0))?, a.get(1))?));
    native!("revealBase64", |s, a| Ok(s.string(&b64(&key_bytes(s, a.get(0))?))));
    // truncate(key, bits) -> key material of the first `bits` bits.
    native!("truncate", |s, a| key_handle(s, truncated(&key_bytes(s, a.get(0))?, a.get(1))?));
    native!("utf8Encode", |s, a| buffer(s, a.get(0).to_string()?.as_bytes()));
    // parseJwk(key material or bytes) -> the JsonWebKey a wrapped key's plaintext holds (see parse_jwk).
    native!("parseJwk", |s, a| parse_jwk(s, a.get(0)));
    native!("digest", |s, a| {
        let hash = Hash::parse(a.get(0))?;
        let out = with_bytes_arg(s, a.get(1), |data| hash.digest(data))?;
        buffer(s, &out)
    });
    // keccak(name, data, outputBytes, first, second, domain[, signature]): SHA-3, cSHAKE, TurboSHAKE,
    // KangarooTwelve and KMAC (keccak.rs). With a signature it is KMAC verification: a boolean. KMAC's `first` is
    // its key (key material), the other algorithms' a byte string.
    native!("keccak", |s, a| {
        let name = str_arg(a.get(0))?;
        let length = u32_arg(a.get(2))? as usize;
        // The output is built in memory: 16 MiB is far beyond any use of a digest or MAC.
        if length > 1 << 24 {
            return Err(operation_error("The output length is too large"));
        }
        let domain = u32_arg(a.get(5))? as u8;
        let out = if matches!(name.as_str(), "KMAC128" | "KMAC256") {
            let bits = if name == "KMAC128" { 128 } else { 256 };
            let key_mat = s.unwrap::<KeyHandle>(a.get(3)).ok_or_else(|| JsError::Type("expected key material".into()))?;
            with_bytes_arg(s, a.get(4), |custom| -> JsResult<Vec<u8>> {
                if custom.is_empty() {
                    let cached = key_mat.get_or_init(|b| Ok(CachedKey::Kmac(Box::new(keccak::CachedKmac::new(bits, b, &[])))))?;
                    if let CachedKey::Kmac(kmac) = cached {
                        if kmac.matches(bits) {
                            return with_bytes_arg(s, a.get(1), |data| kmac.compute(data, length));
                        }
                    }
                }
                with_bytes_arg(s, a.get(1), |data| {
                    keccak::compute(&name, data, length, &key_mat.bytes, custom, domain)
                        .expect("KMAC128/256")
                })
            })??
        } else {
            with_bytes_arg(s, a.get(3), |first| {
                with_bytes_arg(s, a.get(4), |second| {
                    with_bytes_arg(s, a.get(1), |data| keccak::compute(&name, data, length, first, second, domain))
                })
            })???
            .ok_or_else(|| JsError::dom("NotSupportedError", format!("Unrecognized algorithm '{name}'")))?
        };
        if a.get(6).is_undefined() {
            buffer(s, &out)
        } else {
            let eq = with_bytes_arg(s, a.get(6), |sig| keccak::equal(&out, sig))?;
            Ok(s.boolean(eq))
        }
    });
    native!("hmac", |s, a| {
        let hash = Hash::parse(a.get(0))?;
        let key_mat = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let cached = key_mat.get_or_init(|b| Ok(CachedKey::Hmac { hash, key: HmacKey::new(hash, b) }))?;
        let fallback_key;
        let hmac_key = match cached {
            CachedKey::Hmac { hash: h, key } if *h == hash => key,
            _ => {
                fallback_key = HmacKey::new(hash, &key_mat.bytes);
                &fallback_key
            }
        };
        if a.get(3).is_undefined() {
            let out = with_bytes_arg(s, a.get(2), |data| hmac_sign_cached(hmac_key, data))?;
            buffer(s, &out)
        } else {
            let ok = with_bytes_arg(s, a.get(3), |sig| {
                with_bytes_arg(s, a.get(2), |data| hmac_verify_cached(hmac_key, data, sig))
            })??;
            Ok(s.boolean(ok))
        }
    });
    // The ciphers: (encrypt, key material, iv, data, [additional data, tag bytes,] keep). `keep`: the plaintext
    // becomes a key (unwrapKey) and stays native.
    native!("chacha20Poly1305", |s, a| {
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
        let key_mat = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let cached = key_mat.get_or_init(|b| {
            let unbound = UnboundKey::new(&CHACHA20_POLY1305, b)
                .map_err(|_| operation_error("ChaCha20-Poly1305 requires a 256-bit key"))?;
            Ok(CachedKey::RingAead(LessSafeKey::new(unbound)))
        })?;
        let CachedKey::RingAead(key) = cached else {
            return Err(operation_error("Invalid ChaCha20-Poly1305 key"));
        };
        let encrypt = a.get(0).to_bool();
        let out = with_bytes_arg(s, a.get(2), |iv| -> JsResult<Vec<u8>> {
            // Web Crypto supplies the caller's IV for each operation.
            let nonce = Nonce::try_assume_unique_for_key(iv)
                .map_err(|_| operation_error("ChaCha20-Poly1305 requires a 96-bit IV"))?;
            with_bytes_arg(s, a.get(4), |aad_bytes| -> JsResult<Vec<u8>> {
                let aad = Aad::from(aad_bytes);
                with_bytes_arg(s, a.get(3), |data| -> JsResult<Vec<u8>> {
                    if encrypt {
                        // Pre-allocate exact final capacity so seal_in_place_append_tag never reallocates.
                        let mut out = Vec::with_capacity(data.len() + 16);
                        out.extend_from_slice(data);
                        key.seal_in_place_append_tag(nonce, aad, &mut out)
                            .map_err(|_| operation_error("ChaCha20-Poly1305 encryption failed"))?;
                        Ok(out)
                    } else {
                        let mut out = data.to_vec();
                        let plain_len = key
                            .open_in_place(nonce, aad, &mut out)
                            .map_err(|_| operation_error("ChaCha20-Poly1305 decryption failed"))?
                            .len();
                        out.truncate(plain_len);
                        Ok(out)
                    }
                })?
            })?
        })??;
        emit(s, out, a.get(5))
    });
    native!("aesCbc", |s, a| {
        let key_mat = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let cached = key_mat.get_or_init(|b| Ok(CachedKey::Aes(Aes::new(b)?)))?;
        let CachedKey::Aes(aes) = cached else {
            return Err(operation_error("Invalid AES key"));
        };
        let encrypt = a.get(0).to_bool();
        let out = with_bytes_arg(s, a.get(2), |iv| {
            with_bytes_arg(s, a.get(3), |data| aes_cbc_with(aes, encrypt, iv, data))
        })???;
        emit(s, out, a.get(4))
    });
    native!("aesCtr", |s, a| {
        let key_mat = s.unwrap::<KeyHandle>(a.get(0)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let cached = key_mat.get_or_init(|b| Ok(CachedKey::Aes(Aes::new(b)?)))?;
        let CachedKey::Aes(aes) = cached else {
            return Err(operation_error("Invalid AES key"));
        };
        let bits = u32_arg(a.get(2))?;
        let out = with_bytes_arg(s, a.get(1), |counter| {
            with_bytes_arg(s, a.get(3), |data| aes_ctr_with(aes, counter, bits, data))
        })???;
        emit(s, out, a.get(4))
    });
    native!("aesGcm", |s, a| {
        let encrypt = a.get(0).to_bool();
        let key_mat = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let tag_bytes = u32_arg(a.get(5))? as usize;
        let cached = key_mat.get_or_init(|b| {
            let ring = if b.len() == 16 || b.len() == 32 {
                let alg = if b.len() == 16 { &ring::aead::AES_128_GCM } else { &ring::aead::AES_256_GCM };
                let unbound =
                    ring::aead::UnboundKey::new(alg, b).map_err(|_| operation_error("Invalid AES-GCM key"))?;
                Some(ring::aead::LessSafeKey::new(unbound))
            } else {
                None
            };
            Ok(CachedKey::AesGcm { ring, fallback: std::cell::OnceCell::new() })
        })?;
        let CachedKey::AesGcm { ring, fallback } = cached else {
            return Err(operation_error("Invalid AES-GCM key"));
        };
        let out = with_bytes_arg(s, a.get(2), |iv| -> JsResult<Vec<u8>> {
            if iv.is_empty() {
                return Err(operation_error("The AES-GCM iv must not be empty"));
            }
            with_bytes_arg(s, a.get(4), |aad| -> JsResult<Vec<u8>> {
                if iv.len() == 12 && tag_bytes == 16 {
                    if let Some(ring_key) = ring {
                        return with_bytes_arg(s, a.get(3), |data| aes_gcm_ring(ring_key, encrypt, iv, data, aad))?;
                    }
                }
                let fb_key = match fallback.get() {
                    Some(k) => k,
                    None => {
                        let k = GcmFallbackKey::new(&key_mat.bytes)?;
                        let _ = fallback.set(k);
                        fallback.get().unwrap()
                    }
                };
                with_bytes_arg(s, a.get(3), |data| aes_gcm_fallback(fb_key, encrypt, iv, data, aad, tag_bytes))?
            })?
        })??;
        emit(s, out, a.get(6))
    });
    native!("aesOcb", |s, a| {
        let key_mat = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let cached = key_mat.get_or_init(|b| Ok(CachedKey::AesOcb(Box::new(ocb::CachedOcbKey::new(b)?))))?;
        let CachedKey::AesOcb(ocb_key) = cached else {
            return Err(operation_error("Invalid AES key"));
        };
        let encrypt = a.get(0).to_bool();
        let tag_bytes = u32_arg(a.get(5))? as usize;
        let out = with_bytes_arg(s, a.get(2), |iv| {
            with_bytes_arg(s, a.get(4), |aad| {
                with_bytes_arg(s, a.get(3), |data| ocb::ocb_cached(ocb_key, encrypt, iv, aad, data, tag_bytes))
            })
        })????;
        emit(s, out, a.get(6))
    });
    native!("aesKw", |s, a| {
        let wrap = a.get(0).to_bool();
        let key_mat = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let cached = key_mat.get_or_init(|b| Ok(CachedKey::Aes(Aes::new(b)?)))?;
        let CachedKey::Aes(aes) = cached else {
            return Err(operation_error("Invalid AES key"));
        };
        let out = with_bytes_arg(s, a.get(2), |data| aes_kw_with(aes, wrap, data))??;
        emit(s, out, a.get(3))
    });
    // pbkdf2(hash, password key, salt, iterations, bytes, keep) and hkdf(hash, key, salt, info, bytes, keep).
    native!("pbkdf2", |s, a| {
        let hash = Hash::parse(a.get(0))?;
        let password = key_bytes(s, a.get(1))?;
        let iterations = u32_arg(a.get(3))?;
        let bytes = u32_arg(a.get(4))? as usize;
        let out = with_bytes_arg(s, a.get(2), |salt| pbkdf2(hash, &password, salt, iterations, bytes))??;
        emit(s, out, a.get(5))
    });
    native!("hkdf", |s, a| {
        let hash = Hash::parse(a.get(0))?;
        let ikm = key_bytes(s, a.get(1))?;
        let bytes = u32_arg(a.get(4))? as usize;
        let out = with_bytes_arg(s, a.get(2), |salt| {
            with_bytes_arg(s, a.get(3), |info| hkdf(hash, &ikm, salt, info, bytes))
        })???;
        emit(s, out, a.get(5))
    });
    native!("argon2", |s, a| {
        let name = str_arg(a.get(0))?;
        let password = key_bytes(s, a.get(1))?;
        let parallelism = u32_arg(a.get(3))?;
        let memory = u32_arg(a.get(4))?;
        let passes = u32_arg(a.get(5))?;
        let version = u32_arg(a.get(6))?;
        let out_len = u32_arg(a.get(9))? as usize;
        let out = with_bytes_arg(s, a.get(2), |nonce| {
            with_bytes_arg(s, a.get(7), |secret| {
                with_bytes_arg(s, a.get(8), |ad| {
                    argon2::derive(&name, &password, nonce, parallelism, memory, passes, version, secret, ad, out_len)
                })
            })
        })????;
        emit(s, out, a.get(10))
    });
    native!("importAsym", |s, a| {
        import_asym(s, &str_arg(a.get(0))?, &str_arg(a.get(1))?, &str_arg(a.get(2))?, a.get(3))
    });
    native!("exportAsym", |s, a| {
        let private = str_arg(a.get(2))? == "private";
        export_asym(s, &str_arg(a.get(0))?, &str_arg(a.get(1))?, private, &str_arg(a.get(3))?, &key_bytes(s, a.get(4))?)
    });
    native!("supportsRsaGeneration", |s, a| {
        let bits = u32_arg(a.get(0))?;
        let exponent = bytes_arg(s, a.get(1))?;
        Ok(s.boolean(RsaPrivateKey::generation_exponent(bits, &exponent).is_ok()))
    });
    native!("generateAsym", |s, a| {
        let exponent = if a.get(3).is_undefined() { Vec::new() } else { bytes_arg(s, a.get(3))? };
        generate_asym(s, &str_arg(a.get(0))?, &str_arg(a.get(1))?, u32_arg(a.get(2))?, &exponent)
    });
    native!("signAsym", |s, a| {
        let kind = str_arg(a.get(0))?;
        let curve = str_arg(a.get(1))?;
        let hash = if a.get(2).is_undefined() { Hash::Sha256 } else { Hash::parse(a.get(2))? };
        let salt = u32_arg(a.get(3))? as usize;
        let key_mat = s.unwrap::<KeyHandle>(a.get(4)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let context = if a.get(6).is_undefined() { Vec::new() } else { bytes_arg(s, a.get(6))? };
        let out = with_bytes_arg(s, a.get(5), |data| -> JsResult<Vec<u8>> {
            Ok(match kind.as_str() {
                "EC" => {
                    match curve.as_str() {
                        "P-256" => {
                            let cached = key_mat.get_or_init(|b| {
                                let (priv_b, pub_b) = p256_ops::raw_private_and_public(b)?;
                                let ring = ring::signature::EcdsaKeyPair::from_private_key_and_public_key(
                                    &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
                                    &priv_b,
                                    &pub_b,
                                    &ring::rand::SystemRandom::new(),
                                )
                                .ok();
                                Ok(CachedKey::P256Sign { ring, fallback: std::cell::OnceCell::new() })
                            })?;
                            let CachedKey::P256Sign { ring, fallback } = cached else {
                                return Err(data_error("Invalid EC private key"));
                            };
                            if hash == Hash::Sha256 {
                                if let Some(kp) = ring {
                                    return kp
                                        .sign(&ring::rand::SystemRandom::new(), data)
                                        .map(|sig| sig.as_ref().to_vec())
                                        .map_err(|_| operation_error("ECDSA signing failed"));
                                }
                            }
                            let prehash = ecdsa_prehash(&curve, hash, data);
                            let k = match fallback.get() {
                                Some(k) => k,
                                None => {
                                    let _ = fallback.set(p256_ops::parse_signing(&key_mat.bytes)?);
                                    fallback.get().unwrap()
                                }
                            };
                            p256_ops::sign_cached(k, &prehash)?
                        }
                        "P-384" => {
                            let cached = key_mat.get_or_init(|b| {
                                let (priv_b, pub_b) = p384_ops::raw_private_and_public(b)?;
                                let ring = ring::signature::EcdsaKeyPair::from_private_key_and_public_key(
                                    &ring::signature::ECDSA_P384_SHA384_FIXED_SIGNING,
                                    &priv_b,
                                    &pub_b,
                                    &ring::rand::SystemRandom::new(),
                                )
                                .ok();
                                Ok(CachedKey::P384Sign { ring, fallback: std::cell::OnceCell::new() })
                            })?;
                            let CachedKey::P384Sign { ring, fallback } = cached else {
                                return Err(data_error("Invalid EC private key"));
                            };
                            if hash == Hash::Sha384 {
                                if let Some(kp) = ring {
                                    return kp
                                        .sign(&ring::rand::SystemRandom::new(), data)
                                        .map(|sig| sig.as_ref().to_vec())
                                        .map_err(|_| operation_error("ECDSA signing failed"));
                                }
                            }
                            let prehash = ecdsa_prehash(&curve, hash, data);
                            let k = match fallback.get() {
                                Some(k) => k,
                                None => {
                                    let _ = fallback.set(p384_ops::parse_signing(&key_mat.bytes)?);
                                    fallback.get().unwrap()
                                }
                            };
                            p384_ops::sign_cached(k, &prehash)?
                        }
                        "P-521" => {
                            let prehash = ecdsa_prehash(&curve, hash, data);
                            let cached = key_mat.get_or_init(|b| Ok(CachedKey::P521Sign(p521_ops::parse_signing(b)?)))?;
                            let CachedKey::P521Sign(k) = cached else { return Err(data_error("Invalid EC private key")) };
                            p521_ops::sign_cached(k, &prehash)?
                        }
                        other => return Err(JsError::dom("NotSupportedError", format!("Unsupported curve '{other}'"))),
                    }
                }
                "PKCS1" | "PSS" => {
                    let cached = key_mat.get_or_init(|b| Ok(CachedKey::RsaPrivate(rsa_private(b)?)))?;
                    let CachedKey::RsaPrivate(key) = cached else { return Err(data_error("Invalid RSA private key")) };
                    rsa::sign(&kind, hash, salt, key, data)?
                }
                "ML-DSA" => {
                    let cached = key_mat.get_or_init(|b| Ok(CachedKey::MlDsa(Box::new(mldsa::expand_key(&curve, b)?))))?;
                    let CachedKey::MlDsa(key) = cached else { return Err(data_error("Invalid ML-DSA private key")) };
                    mldsa::sign_expanded(&curve, key, data, &context)?
                }
                "Ed25519" => {
                    let cached = key_mat.get_or_init(|b| {
                        let seed: [u8; 32] = b.try_into().map_err(|_| data_error("Invalid Ed25519 private key"))?;
                        let kp = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed)
                            .map_err(|_| data_error("Invalid Ed25519 private key"))?;
                        Ok(CachedKey::Ed25519Sign(kp))
                    })?;
                    let CachedKey::Ed25519Sign(key) = cached else {
                        return Err(data_error("Invalid Ed25519 private key"));
                    };
                    key.sign(data).as_ref().to_vec()
                }
                "Ed448" => {
                    let cached = key_mat.get_or_init(|b| Ok(CachedKey::Ed448Sign(Box::new(curve448::ed448_expand_signing(b)?))))?;
                    let CachedKey::Ed448Sign(key) = cached else {
                        return Err(data_error("Invalid Ed448 private key"));
                    };
                    curve448::ed448_sign_cached(key, data, &context)?
                }
                _ => return Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
            })
        })??;
        buffer(s, &out)
    });
    native!("verifyAsym", |s, a| {
        let kind = str_arg(a.get(0))?;
        let curve = str_arg(a.get(1))?;
        let hash = if a.get(2).is_undefined() { Hash::Sha256 } else { Hash::parse(a.get(2))? };
        let salt = u32_arg(a.get(3))? as usize;
        let key_mat = s.unwrap::<KeyHandle>(a.get(4)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let context = if a.get(7).is_undefined() { Vec::new() } else { bytes_arg(s, a.get(7))? };
        let ok = with_bytes_arg(s, a.get(5), |sig| {
            with_bytes_arg(s, a.get(6), |data| -> JsResult<bool> {
                Ok(match kind.as_str() {
                    "EC" => {
                        match curve.as_str() {
                            "P-256" => {
                                let cached = key_mat.get_or_init(|b| {
                                    let raw = p256_ops::raw_public_uncompressed(b)?;
                                    let uncompressed: [u8; 65] =
                                        raw.try_into().map_err(|_| data_error("Invalid EC public key"))?;
                                    Ok(CachedKey::P256Verify { uncompressed, fallback: std::cell::OnceCell::new() })
                                })?;
                                let CachedKey::P256Verify { uncompressed, fallback } = cached else {
                                    return Err(data_error("Invalid EC public key"));
                                };
                                if hash == Hash::Sha256 {
                                    return Ok(ring::signature::UnparsedPublicKey::new(
                                        &ring::signature::ECDSA_P256_SHA256_FIXED,
                                        uncompressed.as_slice(),
                                    )
                                    .verify(data, sig)
                                    .is_ok());
                                }
                                let prehash = ecdsa_prehash(&curve, hash, data);
                                let k = match fallback.get() {
                                    Some(k) => k,
                                    None => {
                                        let _ = fallback.set(p256_ops::parse_verifying(&key_mat.bytes)?);
                                        fallback.get().unwrap()
                                    }
                                };
                                p256_ops::verify_cached(k, &prehash, sig)
                            }
                            "P-384" => {
                                let cached = key_mat.get_or_init(|b| {
                                    let raw = p384_ops::raw_public_uncompressed(b)?;
                                    let uncompressed: [u8; 97] =
                                        raw.try_into().map_err(|_| data_error("Invalid EC public key"))?;
                                    Ok(CachedKey::P384Verify { uncompressed, fallback: std::cell::OnceCell::new() })
                                })?;
                                let CachedKey::P384Verify { uncompressed, fallback } = cached else {
                                    return Err(data_error("Invalid EC public key"));
                                };
                                if hash == Hash::Sha384 {
                                    return Ok(ring::signature::UnparsedPublicKey::new(
                                        &ring::signature::ECDSA_P384_SHA384_FIXED,
                                        uncompressed.as_slice(),
                                    )
                                    .verify(data, sig)
                                    .is_ok());
                                }
                                let prehash = ecdsa_prehash(&curve, hash, data);
                                let k = match fallback.get() {
                                    Some(k) => k,
                                    None => {
                                        let _ = fallback.set(p384_ops::parse_verifying(&key_mat.bytes)?);
                                        fallback.get().unwrap()
                                    }
                                };
                                p384_ops::verify_cached(k, &prehash, sig)
                            }
                            "P-521" => {
                                let prehash = ecdsa_prehash(&curve, hash, data);
                                let cached = key_mat.get_or_init(|b| Ok(CachedKey::P521Verify(p521_ops::parse_verifying(b)?)))?;
                                let CachedKey::P521Verify(k) = cached else { return Err(data_error("Invalid EC public key")) };
                                p521_ops::verify_cached(k, &prehash, sig)
                            }
                            other => return Err(JsError::dom("NotSupportedError", format!("Unsupported curve '{other}'"))),
                        }
                    }
                    "PKCS1" | "PSS" => {
                        let cached = key_mat.get_or_init(|b| Ok(CachedKey::RsaPublic(rsa_public(b)?)))?;
                        let CachedKey::RsaPublic(key) = cached else { return Err(data_error("Invalid RSA public key")) };
                        rsa::verify(&kind, hash, salt, key, sig, data)
                    }
                    "Ed25519" => {
                        let cached = key_mat.get_or_init(|b| {
                            let public: [u8; 32] = b.try_into().map_err(|_| data_error("Invalid Ed25519 public key"))?;
                            Ok(CachedKey::Ed25519Verify(ed25519_dalek::VerifyingKey::from_bytes(&public).ok()))
                        })?;
                        let CachedKey::Ed25519Verify(key) = cached else {
                            return Err(data_error("Invalid Ed25519 public key"));
                        };
                        if let (Some(key), Ok(sig)) = (key.as_ref(), ed25519_dalek::Signature::from_slice(sig)) {
                            key.verify_strict(data, &sig).is_ok()
                        } else {
                            false
                        }
                    }
                    "Ed448" => {
                        let cached =
                            key_mat.get_or_init(|b| Ok(CachedKey::Ed448Verify(Box::new(curve448::ed448_parse_verifying(b)?))))?;
                        let CachedKey::Ed448Verify(key) = cached else {
                            return Err(data_error("Invalid Ed448 public key"));
                        };
                        curve448::ed448_verify_cached(key, sig, data, &context)?
                    }
                    "ML-DSA" => {
                        let cached =
                            key_mat.get_or_init(|b| Ok(CachedKey::MlDsaPublic(Box::new(mldsa::expand_public(&curve, b)?))))?;
                        let CachedKey::MlDsaPublic(key) = cached else {
                            return Err(data_error("Invalid ML-DSA public key"));
                        };
                        mldsa::verify_expanded(&curve, key, sig, data, &context)?
                    }
                    _ => return Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
                })
            })
        })???;
        Ok(s.boolean(ok))
    });
    native!("rsaOaep", |s, a| {
        let encrypt = a.get(0).to_bool();
        let hash = Hash::parse(a.get(1))?;
        let key_mat = s.unwrap::<KeyHandle>(a.get(3)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let out = with_bytes_arg(s, a.get(2), |label| {
            with_bytes_arg(s, a.get(4), |data| -> JsResult<Vec<u8>> {
                if encrypt {
                    let cached = key_mat.get_or_init(|b| Ok(CachedKey::RsaPublic(rsa_public(b)?)))?;
                    let CachedKey::RsaPublic(key) = cached else { return Err(data_error("Invalid RSA public key")) };
                    rsa::oaep_encrypt(hash, label, key, data)
                } else {
                    let cached = key_mat.get_or_init(|b| Ok(CachedKey::RsaPrivate(rsa_private(b)?)))?;
                    let CachedKey::RsaPrivate(key) = cached else { return Err(data_error("Invalid RSA private key")) };
                    rsa::oaep_decrypt(hash, label, key, data)
                }
            })
        })???;
        emit(s, out, a.get(5))
    });
    // kemEncapsulate(name, public key) -> [ciphertext, shared key material]; kemDecapsulate(name, private key,
    // ciphertext, keep) -> the shared key (material when `keep`, else an ArrayBuffer).
    native!("kemEncapsulate", |s, a| {
        let name = str_arg(a.get(0))?;
        let public = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let (shared, ciphertext) = if hybrid::is_hybrid(&name) {
            let cached = public.get_or_init(|b| Ok(CachedKey::HybridEncaps(Box::new(hybrid::parse_encaps(&name, b)?))))?;
            let CachedKey::HybridEncaps(k) = cached else { return Err(operation_error("Invalid hybrid KEM key")) };
            hybrid::encapsulate_cached(k)?
        } else {
            let cached = public.get_or_init(|b| Ok(CachedKey::MlKemEncaps(mlkem::parse_encaps(&name, b)?)))?;
            let CachedKey::MlKemEncaps(k) = cached else { return Err(operation_error("Invalid ML-KEM key")) };
            mlkem::encapsulate_cached(k)?
        };
        Ok(s.array(&[buffer(s, &ciphertext)?, key_handle(s, shared.to_vec())?])?.value())
    });
    native!("kemDecapsulate", |s, a| {
        let name = str_arg(a.get(0))?;
        let private = s.unwrap::<KeyHandle>(a.get(1)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let shared = with_bytes_arg(s, a.get(2), |ciphertext| -> JsResult<Zeroizing<Vec<u8>>> {
            if hybrid::is_hybrid(&name) {
                let cached = private.get_or_init(|b| Ok(CachedKey::Hybrid(hybrid::expand_decaps(&name, b)?)))?;
                let CachedKey::Hybrid(k) = cached else { return Err(operation_error("Invalid hybrid KEM key")) };
                hybrid::decapsulate_cached(k, ciphertext)
            } else {
                let cached = private.get_or_init(|b| Ok(CachedKey::MlKem(mlkem::expand_decaps(&name, b)?)))?;
                let CachedKey::MlKem(k) = cached else { return Err(operation_error("Invalid ML-KEM key")) };
                mlkem::decapsulate_cached(k, ciphertext)
            }
        })??;
        emit(s, shared.to_vec(), a.get(3))
    });
    // deriveAsym(kind, curve, private key, peer public key) -> the shared secret as key material.
    native!("deriveAsym", |s, a| {
        let kind = str_arg(a.get(0))?;
        let curve = str_arg(a.get(1))?;
        let priv_mat = s.unwrap::<KeyHandle>(a.get(2)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let pub_mat = s.unwrap::<KeyHandle>(a.get(3)).ok_or_else(|| JsError::Type("expected key material".into()))?;
        let out = match kind.as_str() {
            "EC" => match curve.as_str() {
                "P-256" => {
                    let sk = priv_mat.get_or_init(|b| Ok(CachedKey::P256Secret(p256_ops::parse_secret(b)?)))?;
                    let pk = pub_mat.get_or_init(|b| Ok(CachedKey::P256Public(p256_ops::parse_public(b)?)))?;
                    let (CachedKey::P256Secret(s_k), CachedKey::P256Public(p_k)) = (sk, pk) else {
                        return Err(data_error("Invalid EC key"));
                    };
                    p256_ops::derive_cached(s_k, p_k)
                }
                "P-384" => {
                    let sk = priv_mat.get_or_init(|b| Ok(CachedKey::P384Secret(p384_ops::parse_secret(b)?)))?;
                    let pk = pub_mat.get_or_init(|b| Ok(CachedKey::P384Public(p384_ops::parse_public(b)?)))?;
                    let (CachedKey::P384Secret(s_k), CachedKey::P384Public(p_k)) = (sk, pk) else {
                        return Err(data_error("Invalid EC key"));
                    };
                    p384_ops::derive_cached(s_k, p_k)
                }
                "P-521" => {
                    let sk = priv_mat.get_or_init(|b| Ok(CachedKey::P521Secret(p521_ops::parse_secret(b)?)))?;
                    let pk = pub_mat.get_or_init(|b| Ok(CachedKey::P521Public(p521_ops::parse_public(b)?)))?;
                    let (CachedKey::P521Secret(s_k), CachedKey::P521Public(p_k)) = (sk, pk) else {
                        return Err(data_error("Invalid EC key"));
                    };
                    p521_ops::derive_cached(s_k, p_k)
                }
                other => return Err(JsError::dom("NotSupportedError", format!("Unsupported curve '{other}'"))),
            },
            "X25519" => {
                let secret: [u8; 32] = (&priv_mat.bytes[..]).try_into().map_err(|_| data_error("Invalid X25519 private key"))?;
                let peer: [u8; 32] = (&pub_mat.bytes[..]).try_into().map_err(|_| data_error("Invalid X25519 public key"))?;
                let shared = x25519_dalek::StaticSecret::from(secret).diffie_hellman(&x25519_dalek::PublicKey::from(peer));
                if !shared.was_contributory() {
                    return Err(operation_error("The X25519 shared secret is all zeros"));
                }
                shared.as_bytes().to_vec()
            }
            "X448" => curve448::x448_derive(&priv_mat.bytes, &pub_mat.bytes)?,
            _ => return Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
        };
        key_handle(s, out)
    });
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn truncation_keeps_whole_bytes_and_clears_the_unused_low_bits() {
        assert_eq!(truncate_bits(&[0xff, 0xff], None).unwrap(), vec![0xff, 0xff]);
        assert_eq!(truncate_bits(&[0xff, 0xff], Some(9)).unwrap(), vec![0xff, 0x80]);
        assert_eq!(truncate_bits(&[0xff, 0xff], Some(8)).unwrap(), vec![0xff]);
        assert_eq!(truncate_bits(&[0xff, 0xff], Some(0)).unwrap(), Vec::<u8>::new());
        assert_eq!(truncate_bits(&[0xff, 0xff], Some(16)).unwrap(), vec![0xff, 0xff]);
        assert!(truncate_bits(&[0xff], Some(9)).is_err());
    }

    #[test]
    fn a_jwk_member_decodes_as_atob_reads_base64url() {
        assert_eq!(unb64_forgiving("AQID").unwrap(), vec![1, 2, 3]);
        assert_eq!(unb64_forgiving("AQI").unwrap(), vec![1, 2]);
        assert_eq!(unb64_forgiving("").unwrap(), Vec::<u8>::new());
        // Unused trailing bits are dropped, not an error; the URL alphabet only; no padding; no odd length.
        assert_eq!(unb64_forgiving("AR").unwrap(), vec![1]);
        assert_eq!(unb64_forgiving("-_8").unwrap(), vec![0xfb, 0xff]);
        for bad in ["AQ==", "AQ=", "A", "AQ+/", "AQ/_", " AQID", "AQI D", "AQ\nID"] {
            assert!(unb64_forgiving(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn json_members_convert_as_to_string_does() {
        let text = |v: serde_json::Value| json_to_string(&v);
        assert_eq!(text(serde_json::json!("abc")), "abc");
        assert_eq!(text(serde_json::json!(null)), "null");
        assert_eq!(text(serde_json::json!(true)), "true");
        assert_eq!(text(serde_json::json!(1)), "1");
        assert_eq!(text(serde_json::json!(1.5)), "1.5");
        assert_eq!(text(serde_json::json!([1, null, "a"])), "1,,a");
        assert_eq!(text(serde_json::json!({"k": "v"})), "[object Object]");
    }

    #[test]
    fn aes_gcm_matches_nist_test_case_4() {
        // McGrew & Viega GCM spec, test case 4 (96-bit IV, AAD).
        let key = hex("feffe9928665731c6d6a8f9467308308");
        let iv = hex("cafebabefacedbaddecaf888");
        let plain = hex("d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let out = aes_gcm(true, &key, &iv, &plain, &aad, 16).unwrap();
        assert_eq!(&out[plain.len()..], &hex("5bc94fbc3221a5db94fae95ae7121a47")[..]);
        assert_eq!(aes_gcm(false, &key, &iv, &out, &aad, 16).unwrap(), plain);
        let mut bad = out.clone();
        bad[0] ^= 1;
        assert!(aes_gcm(false, &key, &iv, &bad, &aad, 16).is_err());
    }

    #[test]
    fn aes_gcm_long_iv_matches_test_case_6() {
        let key = hex("feffe9928665731c6d6a8f9467308308");
        let iv = hex("9313225df88406e555909c5aff5269aa6a7a9538534f7da1e4c303d2a318a728c3c0c95156809539fcf0e2429a6b525416aedbf5a0de6a57a637b39b");
        let plain = hex("d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39");
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let out = aes_gcm(true, &key, &iv, &plain, &aad, 16).unwrap();
        assert_eq!(&out[plain.len()..], &hex("619cc5aefffe0bfa462af43c1699d050")[..]);
    }

    #[test]
    fn armv8_aes_and_pmull_ghash_match_software() {
        // Test all 3 AES key sizes (128, 192, 256) and multi-block CBC/CTR/GCM/KW/OCB against software reference.
        for key_len in [16usize, 24, 32] {
            let key: Vec<u8> = (0..key_len).map(|i| (i * 17 + 3) as u8).collect();
            let hw = Aes::new(&key).unwrap();
            let soft = match key_len {
                16 => Aes::A128(aes::Aes128::new_from_slice(&key).unwrap()),
                24 => Aes::A192(aes::Aes192::new_from_slice(&key).unwrap()),
                _ => Aes::A256(aes::Aes256::new_from_slice(&key).unwrap()),
            };
            let iv = [0x21u8; 16];
            for data_len in [0usize, 1, 15, 16, 17, 127, 128, 129, 255, 256, 300] {
                let data: Vec<u8> = (0..data_len).map(|i| (i * 31 + 7) as u8).collect();
                let c_hw = aes_cbc_with(&hw, true, &iv, &data).unwrap();
                let c_sw = aes_cbc_with(&soft, true, &iv, &data).unwrap();
                assert_eq!(c_hw, c_sw, "CBC enc mismatch key={key_len} len={data_len}");
                assert_eq!(aes_cbc_with(&hw, false, &iv, &c_hw).unwrap(), data);
                assert_eq!(aes_ctr_with(&hw, &iv, 64, &data).unwrap(), aes_ctr_with(&soft, &iv, 64, &data).unwrap());
                let aad = &data[..data_len.min(73)];
                let gcm_hw = aes_gcm_fallback(&GcmFallbackKey::new(&key).unwrap(), true, &iv[..12], &data, aad, 16).unwrap();
                let mut h = [0u8; 16];
                soft.encrypt(&mut h);
                let gcm_sw_key = GcmFallbackKey {
                    aes: match key_len {
                        16 => Aes::A128(aes::Aes128::new_from_slice(&key).unwrap()),
                        24 => Aes::A192(aes::Aes192::new_from_slice(&key).unwrap()),
                        _ => Aes::A256(aes::Aes256::new_from_slice(&key).unwrap()),
                    },
                    h,
                    #[cfg(target_arch = "aarch64")]
                    pmull: None,
                };
                let gcm_sw = aes_gcm_fallback(&gcm_sw_key, true, &iv[..12], &data, aad, 16).unwrap();
                assert_eq!(gcm_hw, gcm_sw, "GCM fallback mismatch key={key_len} len={data_len}");
                assert_eq!(aes_gcm_fallback(&GcmFallbackKey::new(&key).unwrap(), false, &iv[..12], &gcm_hw, aad, 16).unwrap(), data);
            }
            // RFC 3394 AES-KW test vector (key=00..0f, data=0011..eeff) for 128-bit and round-trip for all sizes
            let kw_in: Vec<u8> = (0..32u8).collect();
            let wrapped = aes_kw_with(&hw, true, &kw_in).unwrap();
            let wrapped_sw = aes_kw_with(&soft, true, &kw_in).unwrap();
            assert_eq!(wrapped, wrapped_sw);
            assert_eq!(aes_kw_with(&hw, false, &wrapped).unwrap(), kw_in);
            let mut bad_w = wrapped.clone();
            bad_w[0] ^= 1;
            assert!(aes_kw_with(&hw, false, &bad_w).is_err());
        }
        // RFC 3394 Section 4.1 128-bit KEK, 128-bit Key Data
        let kek = hex("000102030405060708090A0B0C0D0E0F");
        let kd = hex("00112233445566778899AABBCCDDEEFF");
        let expected = hex("1FA68B0A8112B447AEF34BD8FB5A7B829D3E862371D2CFE5");
        let aes = Aes::new(&kek).unwrap();
        assert_eq!(aes_kw_with(&aes, true, &kd).unwrap(), expected);
        assert_eq!(aes_kw_with(&aes, false, &expected).unwrap(), kd);
        // Hardware SHA-1, HMAC-SHA1, and PBKDF2-HMAC-SHA1 match reference implementations across boundaries
        for len in [0usize, 1, 55, 56, 63, 64, 65, 127, 128, 1000] {
            let msg: Vec<u8> = (0..len).map(|i| (i * 29 + 11) as u8).collect();
            use sha1::Digest as _;
            assert_eq!(Hash::Sha1.digest(&msg), sha1::Sha1::digest(&msg).as_slice(), "SHA-1 mismatch len={len}");
            for key_len in [1usize, 20, 64, 65, 100] {
                let k: Vec<u8> = (0..key_len).map(|i| (i * 17 + 3) as u8).collect();
                let hw_hmac = HmacKey::new(Hash::Sha1, &k);
                let ref_hmac = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &k);
                let tag = hmac_sign_cached(&hw_hmac, &msg);
                assert_eq!(tag, ring::hmac::sign(&ref_hmac, &msg).as_ref(), "HMAC-SHA1 mismatch k={key_len} len={len}");
                assert!(hmac_verify_cached(&hw_hmac, &msg, &tag));
            }
        }
        for (iters, out_len) in [(1u32, 20usize), (2, 32), (100, 64)] {
            let hw = pbkdf2(Hash::Sha1, b"passphrase-long-test", b"salt-value-0123456789", iters, out_len).unwrap();
            let mut ref_out = vec![0u8; out_len];
            ring::pbkdf2::derive(
                ring::pbkdf2::PBKDF2_HMAC_SHA1,
                std::num::NonZeroU32::new(iters).unwrap(),
                b"salt-value-0123456789",
                b"passphrase-long-test",
                &mut ref_out,
            );
            assert_eq!(hw, ref_out, "PBKDF2-SHA1 mismatch iters={iters} len={out_len}");
        }
        // Stitched 8-block ARMv8 AES-GCM fallback matches software across 128B/256B/tail sizes & rejects tampered tags
        let gcm192 = GcmFallbackKey::new(&[0x55u8; 24]).unwrap();
        let gcm192_sw = GcmFallbackKey {
            aes: Aes::A192(aes::Aes192::new_from_slice(&[0x55u8; 24]).unwrap()),
            h: gcm192.h,
            #[cfg(target_arch = "aarch64")]
            pmull: None,
        };
        for len in [0usize, 15, 16, 127, 128, 129, 256, 300] {
            let msg: Vec<u8> = (0..len).map(|i| (i * 41 + 9) as u8).collect();
            let iv = [0x33u8; 12];
            let aad = &msg[..len.min(35)];
            let ct_hw = aes_gcm_fallback(&gcm192, true, &iv, &msg, aad, 16).unwrap();
            let ct_sw = aes_gcm_fallback(&gcm192_sw, true, &iv, &msg, aad, 16).unwrap();
            assert_eq!(ct_hw, ct_sw, "stitched GCM enc mismatch len={len}");
            assert_eq!(aes_gcm_fallback(&gcm192, false, &iv, &ct_hw, aad, 16).unwrap(), msg);
            let mut bad = ct_hw.clone();
            bad[0] ^= 1;
            assert!(aes_gcm_fallback(&gcm192, false, &iv, &bad, aad, 16).is_err());
        }
        // Fused ARMv8 AES-OCB matches generic OCB across sizes and tag lengths
        let ocb_key = ocb::CachedOcbKey::new(&kek).unwrap();
        for len in [0usize, 1, 15, 16, 17, 127, 128, 129, 256, 300] {
            let msg: Vec<u8> = (0..len).map(|i| (i * 37 + 5) as u8).collect();
            let nonce = [0x99u8; 12];
            let aad = &msg[..len.min(40)];
            for tag_len in [8usize, 12, 16] {
                let ct = ocb::ocb_cached(&ocb_key, true, &nonce, aad, &msg, tag_len).unwrap();
                assert_eq!(ocb::ocb_cached(&ocb_key, false, &nonce, aad, &ct, tag_len).unwrap(), msg);
            }
        }
    }

    #[test]
    fn ring_ecdsa_interop_with_rustcrypto() {
        // Verify ring-signed P-256/P-384 signatures verify under RustCrypto and vice versa.
        let rng = ring::rand::SystemRandom::new();
        let (p256_priv, p256_pub) = p256_ops::generate().unwrap();
        let (raw_priv, raw_pub) = p256_ops::raw_private_and_public(&p256_priv).unwrap();
        let ring_kp = ring::signature::EcdsaKeyPair::from_private_key_and_public_key(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &raw_priv,
            &raw_pub,
            &rng,
        )
        .unwrap();
        let msg = b"cross-check message";
        let ring_sig = ring_kp.sign(&rng, msg).unwrap();
        assert!(verify_asym("EC", "P-256", Hash::Sha256, 0, &p256_pub, ring_sig.as_ref(), msg, &[]).unwrap());
        let rc_sig = sign_asym("EC", "P-256", Hash::Sha256, 0, &p256_priv, msg, &[]).unwrap();
        assert!(ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, &raw_pub)
            .verify(msg, &rc_sig)
            .is_ok());

        let (p384_priv, p384_pub) = p384_ops::generate().unwrap();
        let (raw_priv384, raw_pub384) = p384_ops::raw_private_and_public(&p384_priv).unwrap();
        let ring_kp384 = ring::signature::EcdsaKeyPair::from_private_key_and_public_key(
            &ring::signature::ECDSA_P384_SHA384_FIXED_SIGNING,
            &raw_priv384,
            &raw_pub384,
            &rng,
        )
        .unwrap();
        let ring_sig384 = ring_kp384.sign(&rng, msg).unwrap();
        assert!(verify_asym("EC", "P-384", Hash::Sha384, 0, &p384_pub, ring_sig384.as_ref(), msg, &[]).unwrap());
        let rc_sig384 = sign_asym("EC", "P-384", Hash::Sha384, 0, &p384_priv, msg, &[]).unwrap();
        assert!(ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P384_SHA384_FIXED, &raw_pub384)
            .verify(msg, &rc_sig384)
            .is_ok());
    }

    #[test]
    fn aes_cbc_round_trips_and_rejects_bad_padding() {
        let key = [7u8; 16];
        let iv = [1u8; 16];
        for len in [0, 1, 15, 16, 17, 40] {
            let data: Vec<u8> = (0..len as u8).collect();
            let c = aes_cbc(true, &key, &iv, &data).unwrap();
            assert_eq!(c.len(), (len / 16 + 1) * 16);
            assert_eq!(aes_cbc(false, &key, &iv, &c).unwrap(), data);
        }
        assert!(aes_cbc(false, &key, &iv, &[0u8; 15]).is_err());
    }

    #[test]
    fn aes_ctr_wraps_within_its_counter_bits() {
        let key = [3u8; 16];
        let mut counter = [0u8; 16];
        counter[15] = 0xff;
        let data = [0u8; 32];
        // Two blocks with a 1-bit counter: 0xff then 0xfe (the low bit wraps).
        let out = aes_ctr(&key, &counter, 1, &data).unwrap();
        let mut second = counter;
        second[15] = 0xfe;
        assert_eq!(&out[16..], &aes_ctr(&key, &second, 1, &[0u8; 16]).unwrap()[..]);
        assert!(aes_ctr(&key, &counter, 1, &[0u8; 48]).is_err());
    }

    #[test]
    fn hkdf_and_pbkdf2_match_rfc_vectors() {
        // RFC 5869 test case 1.
        let okm = hkdf(
            Hash::Sha256,
            &hex("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
            &hex("000102030405060708090a0b0c"),
            &hex("f0f1f2f3f4f5f6f7f8f9"),
            42,
        )
        .unwrap();
        assert_eq!(okm, hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"));
        // RFC 6070 test case 2.
        assert_eq!(pbkdf2(Hash::Sha1, b"password", b"salt", 2, 20).unwrap(), hex("ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957"));
    }

    #[test]
    fn ecdsa_signs_and_verifies_on_every_curve() {
        for curve in ["P-256", "P-384", "P-521"] {
            let (private, public) = on_curve!(curve, generate()).unwrap();
            for hash in [Hash::Sha1, Hash::Sha256, Hash::Sha384, Hash::Sha512] {
                let signature = sign_asym("EC", curve, hash, 0, &private, b"message", &[]).unwrap();
                assert_eq!(signature.len(), 2 * field_size(curve));
                assert!(verify_asym("EC", curve, hash, 0, &public, &signature, b"message", &[]).unwrap());
                assert!(!verify_asym("EC", curve, hash, 0, &public, &signature, b"other", &[]).unwrap());
            }
            let (other_private, other_public) = on_curve!(curve, generate()).unwrap();
            assert_eq!(
                derive_asym("EC", curve, &private, &other_public).unwrap(),
                derive_asym("EC", curve, &other_private, &public).unwrap()
            );
        }
    }

    #[test]
    fn okp_der_round_trips() {
        for kind in ["Ed25519", "X25519"] {
            let seed = [9u8; 32];
            let public = okp_public_of(kind, &seed).unwrap();
            assert_eq!(okp_import_pkcs8(kind, &okp_pkcs8(kind, &seed)).unwrap(), seed);
            assert_eq!(okp_import_spki(kind, &okp_spki(kind, &public)).unwrap(), public);
            let other = if kind == "Ed25519" { "X25519" } else { "Ed25519" };
            assert!(okp_import_pkcs8(other, &okp_pkcs8(kind, &seed)).is_err());
        }
    }

    #[test]
    fn rsa_signatures_and_oaep_round_trip() {
        let key = RsaPrivateKey::generate(1024, &[1, 0, 1]).unwrap();
        let private = key.to_pkcs8().unwrap();
        let public = key.public().to_spki().unwrap();
        for scheme in ["PKCS1", "PSS"] {
            let signature = sign_asym(scheme, "", Hash::Sha256, 32, &private, b"data", &[]).unwrap();
            assert!(verify_asym(scheme, "", Hash::Sha256, 32, &public, &signature, b"data", &[]).unwrap());
            assert!(!verify_asym(scheme, "", Hash::Sha256, 32, &public, &signature, b"datum", &[]).unwrap());
        }
        let c = rsa_oaep(true, Hash::Sha1, b"label", &public, b"secret").unwrap();
        assert_eq!(rsa_oaep(false, Hash::Sha1, b"label", &private, &c).unwrap(), b"secret");
        // A public key where a private key belongs (and the reverse) is a DataError.
        assert!(sign_asym("PKCS1", "", Hash::Sha256, 0, &public, b"data", &[]).is_err());
        assert!(rsa_oaep(true, Hash::Sha1, b"", &private, b"secret").is_err());
    }
}
