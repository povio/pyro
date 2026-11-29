//! The native half of `crypto.subtle` beyond `digest`: byte-in, byte-out
//! primitives that subtle.js (the WebIDL and Web Crypto algorithm steps, made
//! on a realm's first SubtleCrypto call or `CryptoKey` read) calls through a
//! `natives` object. Nothing here keeps state: key material lives in the
//! script's CryptoKey objects as bytes (raw secret bytes; PKCS #8 / SPKI DER
//! for EC and RSA keys; the raw bytes for Ed25519, X25519, Ed448 and X448; the seed or encapsulation key for the KEMs), so a key is
//! structured-cloned by copying those bytes.
//!
//! Errors carry the Web Crypto exception names: DataError for key data that
//! does not parse, OperationError for a failed operation.

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use base64::Engine as _;
use ghash::universal_hash::UniversalHash;
use hmac::{Hmac, Mac};
use pyro_js::{JsError, JsResult, Object, Scope, Value};
use rsa::{PrivateKey as RsaPrivateKey, PublicKey as RsaPublicKey};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};
use crypto_bigint::zeroize::Zeroizing;

pub(crate) mod dbsc;
mod hybrid;
#[cfg(test)]
mod hybrid_vectors;
mod keccak;
mod mlkem;
#[cfg(test)]
mod mlkem_vectors;
mod ocb;
pub(crate) mod public_key;
mod rsa;

fn data_error(message: impl Into<String>) -> JsError {
    JsError::dom("DataError", message)
}

fn operation_error(message: impl Into<String>) -> JsError {
    JsError::dom("OperationError", message)
}

fn bytes_arg(s: &Scope<'_>, v: Value<'_>) -> JsResult<Vec<u8>> {
    crate::encoding::buffer_source_bytes(s, v)?.ok_or_else(|| JsError::Type("expected a BufferSource".into()))
}

fn buffer<'s>(s: &Scope<'s>, bytes: &[u8]) -> JsResult<Value<'s>> {
    crate::encoding::array_buffer(s, bytes)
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

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha1 => Sha1::digest(data).to_vec(),
            Hash::Sha256 => Sha256::digest(data).to_vec(),
            Hash::Sha384 => Sha384::digest(data).to_vec(),
            Hash::Sha512 => Sha512::digest(data).to_vec(),
        }
    }
}

/// Runs `$body` with `$d` naming the digest type of `$hash`.
macro_rules! with_hash {
    ($hash:expr, $d:ident => $body:expr) => {
        match $hash {
            Hash::Sha1 => {
                type $d = Sha1;
                $body
            }
            Hash::Sha256 => {
                type $d = Sha256;
                $body
            }
            Hash::Sha384 => {
                type $d = Sha384;
                $body
            }
            Hash::Sha512 => {
                type $d = Sha512;
                $body
            }
        }
    };
}

// ----- AES ---------------------------------------------------------------

enum Aes {
    A128(aes::Aes128),
    A192(aes::Aes192),
    A256(aes::Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> JsResult<Aes> {
        Ok(match key.len() {
            16 => Aes::A128(aes::Aes128::new_from_slice(key).expect("16-byte key")),
            24 => Aes::A192(aes::Aes192::new_from_slice(key).expect("24-byte key")),
            32 => Aes::A256(aes::Aes256::new_from_slice(key).expect("32-byte key")),
            _ => return Err(operation_error("AES key data must be 128, 192 or 256 bits")),
        })
    }

    fn encrypt(&self, block: &mut [u8; 16]) {
        let b = aes::Block::from_mut_slice(block);
        match self {
            Aes::A128(c) => c.encrypt_block(b),
            Aes::A192(c) => c.encrypt_block(b),
            Aes::A256(c) => c.encrypt_block(b),
        }
    }

    fn decrypt(&self, block: &mut [u8; 16]) {
        let b = aes::Block::from_mut_slice(block);
        match self {
            Aes::A128(c) => c.decrypt_block(b),
            Aes::A192(c) => c.decrypt_block(b),
            Aes::A256(c) => c.decrypt_block(b),
        }
    }
}

fn xor_into(out: &mut [u8], keystream: &[u8]) {
    for (o, k) in out.iter_mut().zip(keystream) {
        *o ^= k;
    }
}

/// AES-CBC with PKCS #7 padding.
fn aes_cbc(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    let cipher = Aes::new(key)?;
    let mut chain: [u8; 16] = iv.try_into().map_err(|_| operation_error("The AES-CBC iv must be 16 bytes"))?;
    if encrypt {
        let pad = 16 - data.len() % 16;
        let mut out = Vec::with_capacity(data.len() + pad);
        out.extend_from_slice(data);
        out.resize(data.len() + pad, pad as u8);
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
        let mut out = data.to_vec();
        for block in out.chunks_exact_mut(16) {
            let b: &mut [u8; 16] = block.try_into().expect("16-byte chunk");
            let next = *b;
            cipher.decrypt(b);
            xor_into(b, &chain);
            chain = next;
        }
        let pad = *out.last().expect("non-empty") as usize;
        if pad == 0 || pad > 16 || out[out.len() - pad..].iter().any(|&p| p as usize != pad) {
            return Err(operation_error("The AES-CBC padding is invalid"));
        }
        out.truncate(out.len() - pad);
        Ok(out)
    }
}

/// AES-CTR: the rightmost `length` bits of `counter` count blocks, wrapping
/// within those bits; a counter that would repeat is an OperationError.
fn aes_ctr(key: &[u8], counter: &[u8], length: u32, data: &[u8]) -> JsResult<Vec<u8>> {
    let cipher = Aes::new(key)?;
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
    let mut out = data.to_vec();
    for chunk in out.chunks_mut(16) {
        let mut block = value.to_be_bytes();
        cipher.encrypt(&mut block);
        xor_into(chunk, &block);
        value = (value & !mask) | (value.wrapping_add(1) & mask);
    }
    Ok(out)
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
    for chunk in data.chunks_mut(16) {
        let n = u32::from_be_bytes(j[12..].try_into().expect("4 bytes")).wrapping_add(1);
        j[12..].copy_from_slice(&n.to_be_bytes());
        let mut block = j;
        cipher.encrypt(&mut block);
        xor_into(chunk, &block);
    }
}

/// AES-GCM (NIST SP 800-38D) for any IV length and the tag lengths Web
/// Crypto allows; the tag follows the ciphertext.
fn aes_gcm(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8], aad: &[u8], tag_bytes: usize) -> JsResult<Vec<u8>> {
    let cipher = Aes::new(key)?;
    if iv.is_empty() {
        return Err(operation_error("The AES-GCM iv must not be empty"));
    }
    let mut h = [0u8; 16];
    cipher.encrypt(&mut h);
    let j0: [u8; 16] = if iv.len() == 12 {
        let mut j = [0u8; 16];
        j[..12].copy_from_slice(iv);
        j[15] = 1;
        j
    } else {
        gcm_ghash(&h, &[], iv)
    };
    let mut tag_mask = j0;
    cipher.encrypt(&mut tag_mask);
    if encrypt {
        let mut out = data.to_vec();
        gcm_ctr(&cipher, j0, &mut out);
        let mut tag = gcm_ghash(&h, aad, &out);
        xor_into(&mut tag, &tag_mask);
        out.extend_from_slice(&tag[..tag_bytes]);
        Ok(out)
    } else {
        if data.len() < tag_bytes {
            return Err(operation_error("The AES-GCM ciphertext is shorter than its tag"));
        }
        let (body, given) = data.split_at(data.len() - tag_bytes);
        let mut tag = gcm_ghash(&h, aad, body);
        xor_into(&mut tag, &tag_mask);
        let diff = tag[..tag_bytes].iter().zip(given).fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff != 0 {
            return Err(operation_error("The AES-GCM authentication tag does not match"));
        }
        let mut out = body.to_vec();
        gcm_ctr(&cipher, j0, &mut out);
        Ok(out)
    }
}

fn aes_kw(wrap: bool, key: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    macro_rules! kw {
        ($kek:ty) => {{
            let kek = <$kek>::try_from(key).map_err(|_| operation_error("Invalid AES-KW key"))?;
            if wrap {
                kek.wrap_vec(data).map_err(|_| operation_error("The data cannot be wrapped with AES-KW"))
            } else {
                kek.unwrap_vec(data).map_err(|_| operation_error("The data cannot be unwrapped with AES-KW"))
            }
        }};
    }
    if wrap && (data.len() < 16 || !data.len().is_multiple_of(8)) {
        return Err(operation_error("AES-KW data must be a multiple of 8 bytes and at least 16 bytes"));
    }
    match key.len() {
        16 => kw!(aes_kw::KekAes128),
        24 => kw!(aes_kw::KekAes192),
        32 => kw!(aes_kw::KekAes256),
        _ => Err(operation_error("AES key data must be 128, 192 or 256 bits")),
    }
}

// ----- HMAC and key derivation ---------------------------------------------

fn hmac(hash: Hash, key: &[u8], data: &[u8]) -> Vec<u8> {
    with_hash!(hash, D => {
        let mut mac = <Hmac<D> as Mac>::new_from_slice(key).expect("HMAC takes keys of any length");
        mac.update(data);
        mac.finalize().into_bytes().to_vec()
    })
}

fn hmac_verify(hash: Hash, key: &[u8], data: &[u8], signature: &[u8]) -> bool {
    with_hash!(hash, D => {
        let mut mac = <Hmac<D> as Mac>::new_from_slice(key).expect("HMAC takes keys of any length");
        mac.update(data);
        mac.verify_slice(signature).is_ok()
    })
}

fn pbkdf2(hash: Hash, password: &[u8], salt: &[u8], iterations: u32, bytes: usize) -> Vec<u8> {
    let mut out = vec![0u8; bytes];
    with_hash!(hash, D => pbkdf2::pbkdf2_hmac::<D>(password, salt, iterations, &mut out));
    out
}

fn hkdf(hash: Hash, ikm: &[u8], salt: &[u8], info: &[u8], bytes: usize) -> JsResult<Vec<u8>> {
    let mut out = vec![0u8; bytes];
    with_hash!(hash, D => hkdf::Hkdf::<D>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .map_err(|_| operation_error("The HKDF length is too large for the hash"))?);
    Ok(out)
}

// ----- Elliptic curves (NIST) ---------------------------------------------

/// The NIST curve operations over SPKI (public) and PKCS #8 (private) DER.
macro_rules! nist_curve {
    ($m:ident, $c:ident) => {
        mod $m {
            use super::{data_error, operation_error};
            use pyro_js::{JsError, JsResult};
            use $c::ecdsa::signature::hazmat::{PrehashSigner, PrehashVerifier};
            use $c::ecdsa::{Signature, SigningKey, VerifyingKey};
            use $c::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
            use $c::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey};
            use $c::{AffinePoint, EncodedPoint, FieldBytes, PublicKey, SecretKey};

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
                let point = EncodedPoint::from_affine_coordinates(FieldBytes::from_slice(x), FieldBytes::from_slice(y), false);
                Option::<AffinePoint>::from(AffinePoint::from_encoded_point(&point))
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
                Ok(public(spki)?.to_encoded_point(false).as_bytes().to_vec())
            }
            fn xy(key: &PublicKey) -> (Vec<u8>, Vec<u8>) {
                let point = key.to_encoded_point(false);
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
                let key = SecretKey::random(&mut rand_core::OsRng);
                Ok((pkcs8(&key)?, spki(&key.public_key())?))
            }
            /// `prehash` is the message digest, left-padded to the field size
            /// when shorter (its integer value is what ECDSA signs).
            pub(super) fn sign(der: &[u8], prehash: &[u8]) -> JsResult<Vec<u8>> {
                let key = SigningKey::from_bytes(&secret(der)?.to_bytes())
                    .map_err(|_| data_error("Invalid EC private key"))?;
                let signature: Signature =
                    key.sign_prehash(prehash).map_err(|e: $c::ecdsa::Error| JsError::dom("OperationError", e.to_string()))?;
                Ok(signature.to_bytes().to_vec())
            }
            pub(super) fn verify(spki: &[u8], prehash: &[u8], signature: &[u8]) -> JsResult<bool> {
                let key = VerifyingKey::from_sec1_bytes(public(spki)?.to_encoded_point(false).as_bytes())
                    .map_err(|_| data_error("Invalid EC public key"))?;
                let Ok(signature) = Signature::from_slice(signature) else { return Ok(false) };
                Ok(key.verify_prehash(prehash, &signature).is_ok())
            }
            pub(super) fn derive(der: &[u8], spki: &[u8]) -> JsResult<Vec<u8>> {
                let shared = $c::ecdh::diffie_hellman(secret(der)?.to_nonzero_scalar(), public(spki)?.as_affine());
                Ok(shared.raw_secret_bytes().to_vec())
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

// ----- Ed25519 / X25519 / Ed448 / X448 (the Secure Curves: raw key bytes, RFC 8410 DER) ---------

use p256::pkcs8::der::Decode as _;
use p256::pkcs8::ObjectIdentifier;

const OID_ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
const OID_X25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.110");
const OID_X448: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.111");
const OID_ED448: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.113");

/// Byte length of an OKP algorithm's private key and of its public key (the same for each:
/// RFC 8032 and RFC 7748, Ed25519 and X25519 32, X448 56, Ed448 57).
fn okp_len(kind: &str) -> usize {
    match kind {
        "Ed448" => 57,
        "X448" => 56,
        _ => 32,
    }
}

/// The last arc of the algorithm's OID (1.3.101.x, RFC 8410).
fn okp_arc(kind: &str) -> u8 {
    match kind {
        "Ed25519" => 0x70,
        "X25519" => 0x6e,
        "Ed448" => 0x71,
        _ => 0x6f,
    }
}

fn okp_oid(kind: &str) -> ObjectIdentifier {
    match kind {
        "Ed25519" => OID_ED25519,
        "X25519" => OID_X25519,
        "Ed448" => OID_ED448,
        _ => OID_X448,
    }
}

/// RFC 8410 SPKI of a public key (every length here keeps the DER lengths below 128).
fn okp_spki(kind: &str, public: &[u8]) -> Vec<u8> {
    let n = public.len();
    let mut out = vec![0x30, (10 + n) as u8, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, okp_arc(kind), 0x03, (n + 1) as u8, 0x00];
    out.extend_from_slice(public);
    out
}

/// RFC 8410 PKCS #8 (version 1, no public key) of a private key.
fn okp_pkcs8(kind: &str, private: &[u8]) -> Vec<u8> {
    let n = private.len();
    let mut out = vec![
        0x30, (14 + n) as u8, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, okp_arc(kind), 0x04, (n + 2) as u8,
        0x04, n as u8,
    ];
    out.extend_from_slice(private);
    out
}

fn okp_import_pkcs8(kind: &str, der: &[u8]) -> JsResult<Vec<u8>> {
    let info = p256::pkcs8::PrivateKeyInfo::from_der(der).map_err(|_| data_error("Invalid PKCS #8 key data"))?;
    if info.algorithm.oid != okp_oid(kind) || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {kind} key")));
    }
    // CurvePrivateKey ::= OCTET STRING
    let key = p256::pkcs8::der::asn1::OctetStringRef::from_der(info.private_key)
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

/// Only the length: as in Chromium, any 32 bytes import, and a point that does
/// not decode (or has small order) fails at verification instead (Ed448 and X448 alike).
fn okp_check_public(kind: &str, key: &[u8]) -> JsResult<()> {
    if key.len() != okp_len(kind) {
        return Err(data_error("Invalid public key length"));
    }
    Ok(())
}

fn okp_public_of(kind: &str, private: &[u8]) -> JsResult<Vec<u8>> {
    if private.len() != okp_len(kind) {
        return Err(data_error("Invalid private key length"));
    }
    Ok(match kind {
        // The signing key expands the seed with SHAKE256 (RFC 8032 5.2.5) and zeroizes itself on drop.
        "Ed448" => ed448_signing_key(private)?.verifying_key().to_bytes().to_vec(),
        "X448" => x448::PublicKey::from(&x448_secret(private)?).as_bytes().to_vec(),
        "Ed25519" => {
            let bytes: [u8; 32] = private.try_into().map_err(|_| data_error("Invalid private key length"))?;
            ed25519_dalek::SigningKey::from_bytes(&bytes).verifying_key().to_bytes().to_vec()
        }
        _ => {
            let bytes: [u8; 32] = private.try_into().map_err(|_| data_error("Invalid private key length"))?;
            x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(bytes)).to_bytes().to_vec()
        }
    })
}

fn ed448_signing_key(seed: &[u8]) -> JsResult<ed448_goldilocks::SigningKey> {
    ed448_goldilocks::SigningKey::try_from(seed).map_err(|_| data_error("Invalid Ed448 private key"))
}

/// The X448 private key: RFC 7748 clamping happens inside `StaticSecret` (on its own copy), the stored
/// bytes stay as generated or imported, so they export unchanged.
fn x448_secret(private: &[u8]) -> JsResult<x448::StaticSecret> {
    let bytes = Zeroizing::new(<[u8; 56]>::try_from(private).map_err(|_| data_error("Invalid X448 private key"))?);
    Ok(x448::StaticSecret::from(*bytes))
}

/// RFC 8032 5.2: a context is at most 255 bytes (the dom4 prefix has a one-byte length).
fn ed448_context(context: &[u8]) -> JsResult<&[u8]> {
    if context.len() > 255 {
        return Err(operation_error("The Ed448 context must be at most 255 bytes"));
    }
    Ok(context)
}

// ----- RSA (rsa.rs) -------------------------------------------------------

fn rsa_private(der: &[u8]) -> JsResult<RsaPrivateKey> {
    RsaPrivateKey::from_pkcs8(der)
}

fn rsa_public(der: &[u8]) -> JsResult<RsaPublicKey> {
    RsaPublicKey::from_spki(der)
}

// ----- The natives object --------------------------------------------------

/// An `importKey` result for subtle.js: `[type, material, modulusLength,
/// publicExponent]`, the last two for RSA only.
fn imported<'s>(s: &Scope<'s>, private: bool, material: &[u8], rsa: Option<&RsaPublicKey>) -> JsResult<Value<'s>> {
    let mut items = vec![s.string(if private { "private" } else { "public" }), buffer(s, material)?];
    if let Some(key) = rsa {
        items.push(s.number(key.bits() as f64));
        items.push(buffer(s, &key.e_bytes())?);
    }
    Ok(s.array(&items)?.value())
}

fn strings<'s>(s: &Scope<'s>, parts: &[&[u8]]) -> JsResult<Value<'s>> {
    let items: Vec<Value<'s>> = parts.iter().map(|p| s.string(&b64(p))).collect();
    Ok(s.array(&items)?.value())
}

/// JWK members as subtle.js passes them: an array of strings or undefined.
fn jwk_parts(v: Value<'_>, count: u32) -> JsResult<Vec<Option<Vec<u8>>>> {
    let array = v.as_object().ok_or_else(|| JsError::Type("expected JWK members".into()))?;
    (0..count)
        .map(|i| {
            let item = array.get_index(i)?;
            if item.is_undefined() {
                Ok(None)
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
/// "X25519", "Ed448", "X448" or "KEM" (ML-KEM and the hybrid KEMs; `curve` is the algorithm name);
/// for "jwk", `data` is the member strings ([d, x, y] for EC, [d, x] for OKP,
/// [pub, priv] for the KEMs, [n, e, d, p, q, dp, dq, qi] for RSA).
fn import_asym<'s>(s: &Scope<'s>, kind: &str, curve: &str, format: &str, data: Value<'s>) -> JsResult<Value<'s>> {
    match (kind, format) {
        ("EC", "pkcs8") => imported(s, true, &on_curve!(curve, import_pkcs8(&bytes_arg(s, data)?))?, None),
        ("EC", "spki") => imported(s, false, &on_curve!(curve, import_spki(&bytes_arg(s, data)?))?, None),
        ("EC", "raw") => imported(s, false, &on_curve!(curve, import_raw(&bytes_arg(s, data)?))?, None),
        ("EC", "jwk") => {
            let parts = jwk_parts(data, 3)?;
            let x = required(&parts[1], "x")?;
            let y = required(&parts[2], "y")?;
            match &parts[0] {
                Some(d) => imported(s, true, &on_curve!(curve, import_jwk_private(d, &x, &y))?, None),
                None => imported(s, false, &on_curve!(curve, import_jwk_public(&x, &y))?, None),
            }
        }
        ("Ed25519" | "X25519" | "Ed448" | "X448", "pkcs8") => {
            imported(s, true, &okp_import_pkcs8(kind, &bytes_arg(s, data)?)?, None)
        }
        ("Ed25519" | "X25519" | "Ed448" | "X448", "spki") => {
            imported(s, false, &okp_import_spki(kind, &bytes_arg(s, data)?)?, None)
        }
        ("Ed25519" | "X25519" | "Ed448" | "X448", "raw") => {
            let key = bytes_arg(s, data)?;
            okp_check_public(kind, &key)?;
            imported(s, false, &key, None)
        }
        ("Ed25519" | "X25519" | "Ed448" | "X448", "jwk") => {
            let parts = jwk_parts(data, 2)?;
            let x = required(&parts[1], "x")?;
            okp_check_public(kind, &x)?;
            match &parts[0] {
                Some(d) => {
                    // `d` is the private key (a seed for Ed448): it must be its full length and give `x`.
                    let d = Zeroizing::new(d.clone());
                    if d.len() != okp_len(kind) || okp_public_of(kind, &d)? != x {
                        return Err(data_error("The JWK d member does not match x"));
                    }
                    imported(s, true, &d, None)
                }
                None => imported(s, false, &x, None),
            }
        }
        // The AKP JWK: `data` is `[pub, priv]`. A private key's `pub` must be the one its seed generates.
        ("KEM", "jwk") => {
            let parts = jwk_parts(data, 2)?;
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
            let (private, material) = kem_import(curve, format, &bytes_arg(s, data)?)?;
            imported(s, private, &material, None)
        }
        ("RSA", "pkcs8") => {
            let key = rsa_private(&bytes_arg(s, data)?)?;
            imported(s, true, &key.to_pkcs8()?, Some(key.public()))
        }
        ("RSA", "spki") => {
            let key = rsa_public(&bytes_arg(s, data)?)?;
            imported(s, false, &key.to_spki()?, Some(&key))
        }
        ("RSA", "jwk") => {
            let p = jwk_parts(data, 8)?;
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
        ("Ed25519" | "X25519" | "Ed448" | "X448", "raw", false) => buffer(s, material),
        ("Ed25519" | "X25519" | "Ed448" | "X448", "spki", false) => buffer(s, &okp_spki(kind, material)),
        ("Ed25519" | "X25519" | "Ed448" | "X448", "pkcs8", true) => buffer(s, &okp_pkcs8(kind, material)),
        ("Ed25519" | "X25519" | "Ed448" | "X448", "jwk", false) => strings(s, &[material]),
        ("Ed25519" | "X25519" | "Ed448" | "X448", "jwk", true) => {
            strings(s, &[material, &okp_public_of(kind, material)?])
        }
        // The AKP JWK members `[pub, priv]` (`priv`, the seed, only for a private key).
        ("KEM", "jwk", false) => strings(s, &[material]),
        ("KEM", "jwk", true) => strings(s, &[&kem_public_of(curve, material)?, material]),
        ("KEM", "spki", false) if mlkem::is_ml_kem(curve) => buffer(s, &mlkem::spki(curve, material)?),
        ("KEM", "pkcs8", true) if mlkem::is_ml_kem(curve) => buffer(s, &mlkem::pkcs8(curve, material)?),
        ("KEM", "raw-public", false) | ("KEM", "raw-seed", true) => buffer(s, material),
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
/// `[private material, public material, modulusLength?, publicExponent?]`.
fn generate_asym<'s>(s: &Scope<'s>, kind: &str, curve: &str, bits: u32, exponent: &[u8]) -> JsResult<Value<'s>> {
    let (private, public) = match kind {
        "EC" => on_curve!(curve, generate())?,
        "Ed25519" | "X25519" | "Ed448" | "X448" => {
            // Any random string of the key length is a valid Ed25519/Ed448 seed or X25519/X448 private key.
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
        "RSA" => {
            let key = RsaPrivateKey::generate(bits, exponent)?;
            (key.to_pkcs8()?, key.public().to_spki()?)
        }
        _ => return Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    };
    Ok(s.array(&[buffer(s, &private)?, buffer(s, &public)?])?.value())
}

/// RSA-OAEP: encrypt with an SPKI key or decrypt with a PKCS #8 key.
fn rsa_oaep(encrypt: bool, hash: Hash, label: &[u8], der: &[u8], data: &[u8]) -> JsResult<Vec<u8>> {
    if encrypt {
        rsa::oaep_encrypt(hash, label, &rsa_public(der)?, data)
    } else {
        rsa::oaep_decrypt(hash, label, &rsa_private(der)?, data)
    }
}

fn sign_asym(
    kind: &str,
    curve: &str,
    hash: Hash,
    salt: usize,
    der: &[u8],
    data: &[u8],
    context: &[u8],
) -> JsResult<Vec<u8>> {
    match kind {
        "EC" => on_curve!(curve, sign(der, &ecdsa_prehash(curve, hash, data))),
        // RFC 8032 5.2.6 with the Ed448Params context (empty when absent).
        "Ed448" => {
            let signature = ed448_signing_key(der)?
                .sign_ctx(ed448_context(context)?, data)
                .map_err(|_| operation_error("Ed448 signing failed"))?;
            Ok(signature.to_bytes().to_vec())
        }
        "Ed25519" => {
            use ed25519_dalek::Signer;
            let seed: [u8; 32] = der.try_into().map_err(|_| data_error("Invalid Ed25519 private key"))?;
            Ok(ed25519_dalek::SigningKey::from_bytes(&seed).sign(data).to_bytes().to_vec())
        }
        "PKCS1" | "PSS" => rsa::sign(kind, hash, salt, &rsa_private(der)?, data),
        _ => Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    }
}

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
        // RFC 8032 5.2.7: a public key that does not decode (or is the identity), a malformed or
        // non-canonical signature, and a wrong signature all verify as false.
        "Ed448" => {
            let public: [u8; 57] = der.try_into().map_err(|_| data_error("Invalid Ed448 public key"))?;
            let context = ed448_context(context)?;
            let Ok(key) = ed448_goldilocks::VerifyingKey::from_bytes(&public) else { return Ok(false) };
            let Ok(signature) = ed448_goldilocks::Signature::from_slice(signature) else { return Ok(false) };
            Ok(key.verify_ctx(&signature, context, data).is_ok())
        }
        "Ed25519" => {
            let public: [u8; 32] = der.try_into().map_err(|_| data_error("Invalid Ed25519 public key"))?;
            let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&public) else { return Ok(false) };
            let Ok(signature) = ed25519_dalek::Signature::from_slice(signature) else { return Ok(false) };
            // Strict: small-order keys and R values do not verify, as in Chromium.
            Ok(key.verify_strict(data, &signature).is_ok())
        }
        "PKCS1" | "PSS" => Ok(rsa::verify(kind, hash, salt, &rsa_public(der)?, signature, data)),
        _ => Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    }
}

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
        "X448" => {
            let peer: [u8; 56] = public.try_into().map_err(|_| data_error("Invalid X448 public key"))?;
            let peer = x448::PublicKey::from_bytes_unchecked(&peer).ok_or_else(|| data_error("Invalid X448 public key"))?;
            let shared = x448_secret(private)?.diffie_hellman(&peer);
            // RFC 7748 6.2: a small-order peer point gives the all-zero output; Web Crypto throws OperationError
            // for it. The fold looks at every byte, so only "all zero or not" (public by this very error) leaks.
            if shared.as_bytes().iter().fold(0u8, |all, byte| all | byte) == 0 {
                return Err(operation_error("The X448 shared secret is all zeros"));
            }
            Ok(shared.as_bytes().to_vec())
        }
        _ => Err(JsError::dom("NotSupportedError", "Unsupported algorithm")),
    }
}

/// An optional BufferSource argument: empty when undefined.
fn optional_bytes(s: &Scope<'_>, v: Value<'_>) -> JsResult<Vec<u8>> {
    if v.is_undefined() {
        Ok(Vec::new())
    } else {
        bytes_arg(s, v)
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

fn public_material(kind: &str, curve: &str, material: &[u8]) -> JsResult<Vec<u8>> {
    match kind {
        "EC" => on_curve!(curve, public_of(material)),
        "RSA" => rsa_private(material)?.public().to_spki(),
        "KEM" => kem_public_of(curve, material),
        "Ed25519" | "X25519" | "Ed448" | "X448" => okp_public_of(kind, material),
        _ => Err(operation_error("Unsupported public key type")),
    }
}

/// The object subtle.js receives: one function per primitive.
pub(crate) fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let n = s.object();
    macro_rules! native {
        ($name:literal, |$s:ident, $a:ident| $body:expr) => {
            n.set($name, s.function($name, |$s, _this, $a| $body)?.value())?;
        };
    }
    native!("random", |s, a| {
        let mut bytes = vec![0u8; u32_arg(a.get(0))? as usize];
        getrandom::fill(&mut bytes).map_err(|e| operation_error(e.to_string()))?;
        buffer(s, &bytes)
    });
    native!("digest", |s, a| buffer(s, &Hash::parse(a.get(0))?.digest(&bytes_arg(s, a.get(1))?)));
    // keccak(name, data, outputBytes, first, second, domain[, signature]): SHA-3, cSHAKE, TurboSHAKE,
    // KangarooTwelve and KMAC (keccak.rs). With a signature it is KMAC verification: a boolean.
    native!("keccak", |s, a| {
        let name = str_arg(a.get(0))?;
        let data = bytes_arg(s, a.get(1))?;
        let length = u32_arg(a.get(2))? as usize;
        // The output is built in memory: 16 MiB is far beyond any use of a digest or MAC.
        if length > 1 << 24 {
            return Err(operation_error("The output length is too large"));
        }
        let (first, second) = (bytes_arg(s, a.get(3))?, bytes_arg(s, a.get(4))?);
        let domain = u32_arg(a.get(5))? as u8;
        let out = keccak::compute(&name, &data, length, &first, &second, domain)
            .ok_or_else(|| JsError::dom("NotSupportedError", format!("Unrecognized algorithm '{name}'")))?;
        if a.get(6).is_undefined() {
            buffer(s, &out)
        } else {
            Ok(s.boolean(keccak::equal(&out, &bytes_arg(s, a.get(6))?)))
        }
    });
    native!("hmac", |s, a| {
        let hash = Hash::parse(a.get(0))?;
        let (key, data) = (bytes_arg(s, a.get(1))?, bytes_arg(s, a.get(2))?);
        if a.get(3).is_undefined() {
            buffer(s, &hmac(hash, &key, &data))
        } else {
            Ok(s.boolean(hmac_verify(hash, &key, &data, &bytes_arg(s, a.get(3))?)))
        }
    });
    native!("chacha20Poly1305", |s, a| {
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
        let key = UnboundKey::new(&CHACHA20_POLY1305, &bytes_arg(s, a.get(1))?)
            .map_err(|_| operation_error("ChaCha20-Poly1305 requires a 256-bit key"))?;
        // Web Crypto supplies the caller's IV for each operation.
        let nonce = Nonce::try_assume_unique_for_key(&bytes_arg(s, a.get(2))?)
            .map_err(|_| operation_error("ChaCha20-Poly1305 requires a 96-bit IV"))?;
        let mut bytes = bytes_arg(s, a.get(3))?;
        let aad = Aad::from(bytes_arg(s, a.get(4))?);
        let key = LessSafeKey::new(key);
        if a.get(0).to_bool() {
            key.seal_in_place_append_tag(nonce, aad, &mut bytes)
                .map_err(|_| operation_error("ChaCha20-Poly1305 encryption failed"))?;
            buffer(s, &bytes)
        } else {
            let plaintext = key.open_in_place(nonce, aad, &mut bytes)
                .map_err(|_| operation_error("ChaCha20-Poly1305 decryption failed"))?;
            buffer(s, plaintext)
        }
    });
    native!("aesCbc", |s, a| {
        let out =
            aes_cbc(a.get(0).to_bool(), &bytes_arg(s, a.get(1))?, &bytes_arg(s, a.get(2))?, &bytes_arg(s, a.get(3))?)?;
        buffer(s, &out)
    });
    native!("aesCtr", |s, a| {
        let out =
            aes_ctr(&bytes_arg(s, a.get(0))?, &bytes_arg(s, a.get(1))?, u32_arg(a.get(2))?, &bytes_arg(s, a.get(3))?)?;
        buffer(s, &out)
    });
    native!("aesGcm", |s, a| {
        let out = aes_gcm(
            a.get(0).to_bool(),
            &bytes_arg(s, a.get(1))?,
            &bytes_arg(s, a.get(2))?,
            &bytes_arg(s, a.get(3))?,
            &bytes_arg(s, a.get(4))?,
            u32_arg(a.get(5))? as usize,
        )?;
        buffer(s, &out)
    });
    native!("aesOcb", |s, a| {
        let out = ocb::ocb(
            &Aes::new(&bytes_arg(s, a.get(1))?)?,
            a.get(0).to_bool(),
            &bytes_arg(s, a.get(2))?,
            &bytes_arg(s, a.get(4))?,
            &bytes_arg(s, a.get(3))?,
            u32_arg(a.get(5))? as usize,
        )?;
        buffer(s, &out)
    });
    native!("aesKw", |s, a| buffer(
        s,
        &aes_kw(a.get(0).to_bool(), &bytes_arg(s, a.get(1))?, &bytes_arg(s, a.get(2))?)?
    ));
    native!("pbkdf2", |s, a| {
        let out = pbkdf2(
            Hash::parse(a.get(0))?,
            &bytes_arg(s, a.get(1))?,
            &bytes_arg(s, a.get(2))?,
            u32_arg(a.get(3))?,
            u32_arg(a.get(4))? as usize,
        );
        buffer(s, &out)
    });
    native!("hkdf", |s, a| {
        let out = hkdf(
            Hash::parse(a.get(0))?,
            &bytes_arg(s, a.get(1))?,
            &bytes_arg(s, a.get(2))?,
            &bytes_arg(s, a.get(3))?,
            u32_arg(a.get(4))? as usize,
        )?;
        buffer(s, &out)
    });
    native!("importAsym", |s, a| {
        import_asym(s, &str_arg(a.get(0))?, &str_arg(a.get(1))?, &str_arg(a.get(2))?, a.get(3))
    });
    native!("exportAsym", |s, a| {
        let private = str_arg(a.get(2))? == "private";
        export_asym(s, &str_arg(a.get(0))?, &str_arg(a.get(1))?, private, &str_arg(a.get(3))?, &bytes_arg(s, a.get(4))?)
    });
    native!("supportsRsaGeneration", |s, a| {
        let bits = u32_arg(a.get(0))?;
        let exponent = bytes_arg(s, a.get(1))?;
        Ok(s.boolean(RsaPrivateKey::generation_exponent(bits, &exponent).is_ok()))
    });
    native!("foreignKey", |s, a| crate::crypto::foreign_key(s, a.get(0)));
    native!("rejectOnTask", |s, a| {
        let page = crate::target::page_of(s)?;
        let error = pyro_js::Persistent::new(s, a.get(0));
        let realm = s.realm().downgrade();
        let d = s.deferred()?;
        let promise = d.promise.get(s);
        page.post_task(Box::new(move || {
            let Some(realm) = realm.upgrade() else { return };
            if let Ok(scope) = realm.scope() {
                let _ = d.reject(&scope, error.get(&scope));
            }
        }));
        Ok(promise)
    });
    native!("publicOf", |s, a| public_key::request(
        s, str_arg(a.get(0))?, str_arg(a.get(1))?, bytes_arg(s, a.get(2))?, a.get(3)
    ));
    native!("generateAsym", |s, a| {
        let exponent = if a.get(3).is_undefined() { Vec::new() } else { bytes_arg(s, a.get(3))? };
        generate_asym(s, &str_arg(a.get(0))?, &str_arg(a.get(1))?, u32_arg(a.get(2))?, &exponent)
    });
    native!("signAsym", |s, a| {
        let hash = if a.get(2).is_undefined() { Hash::Sha256 } else { Hash::parse(a.get(2))? };
        let out = sign_asym(
            &str_arg(a.get(0))?,
            &str_arg(a.get(1))?,
            hash,
            u32_arg(a.get(3))? as usize,
            &Zeroizing::new(bytes_arg(s, a.get(4))?),
            &bytes_arg(s, a.get(5))?,
            &optional_bytes(s, a.get(6))?,
        )?;
        buffer(s, &out)
    });
    native!("verifyAsym", |s, a| {
        let hash = if a.get(2).is_undefined() { Hash::Sha256 } else { Hash::parse(a.get(2))? };
        let ok = verify_asym(
            &str_arg(a.get(0))?,
            &str_arg(a.get(1))?,
            hash,
            u32_arg(a.get(3))? as usize,
            &bytes_arg(s, a.get(4))?,
            &bytes_arg(s, a.get(5))?,
            &bytes_arg(s, a.get(6))?,
            &optional_bytes(s, a.get(7))?,
        )?;
        Ok(s.boolean(ok))
    });
    native!("rsaOaep", |s, a| {
        let out = rsa_oaep(
            a.get(0).to_bool(),
            Hash::parse(a.get(1))?,
            &bytes_arg(s, a.get(2))?,
            &bytes_arg(s, a.get(3))?,
            &bytes_arg(s, a.get(4))?,
        )?;
        buffer(s, &out)
    });
    // kemEncapsulate(name, public) -> [ciphertext, shared key]; kemDecapsulate(name, private, ciphertext) -> shared key.
    native!("kemEncapsulate", |s, a| {
        let name = str_arg(a.get(0))?;
        let public = bytes_arg(s, a.get(1))?;
        let (shared, ciphertext) =
            if hybrid::is_hybrid(&name) { hybrid::encapsulate(&name, &public)? } else { mlkem::encapsulate(&name, &public)? };
        Ok(s.array(&[buffer(s, &ciphertext)?, buffer(s, &shared)?])?.value())
    });
    native!("kemDecapsulate", |s, a| {
        let private = Zeroizing::new(bytes_arg(s, a.get(1))?);
        let name = str_arg(a.get(0))?;
        let ciphertext = bytes_arg(s, a.get(2))?;
        let shared = if hybrid::is_hybrid(&name) {
            hybrid::decapsulate(&name, &private, &ciphertext)?
        } else {
            mlkem::decapsulate(&name, &private, &ciphertext)?
        };
        buffer(s, &shared)
    });
    native!("deriveAsym", |s, a| {
        let private = Zeroizing::new(bytes_arg(s, a.get(2))?);
        let out = Zeroizing::new(derive_asym(&str_arg(a.get(0))?, &str_arg(a.get(1))?, &private, &bytes_arg(s, a.get(3))?)?);
        buffer(s, &out)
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
        assert_eq!(pbkdf2(Hash::Sha1, b"password", b"salt", 2, 20), hex("ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957"));
    }

    #[test]
    fn ecdsa_signs_and_verifies_on_every_curve() {
        for curve in ["P-256", "P-384", "P-521"] {
            let (private, public) = on_curve!(curve, generate()).unwrap();
            for hash in [Hash::Sha1, Hash::Sha256, Hash::Sha384, Hash::Sha512] {
                let signature = sign_asym("EC", curve, hash, 0, &private, b"message", b"").unwrap();
                assert_eq!(signature.len(), 2 * field_size(curve));
                assert!(verify_asym("EC", curve, hash, 0, &public, &signature, b"message", b"").unwrap());
                assert!(!verify_asym("EC", curve, hash, 0, &public, &signature, b"other", b"").unwrap());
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
        for kind in ["Ed25519", "X25519", "Ed448", "X448"] {
            let seed = vec![9u8; okp_len(kind)];
            let public = okp_public_of(kind, &seed).unwrap();
            assert_eq!(okp_import_pkcs8(kind, &okp_pkcs8(kind, &seed)).unwrap(), seed);
            assert_eq!(okp_import_spki(kind, &okp_spki(kind, &public)).unwrap(), public);
            let other = if kind == "Ed25519" { "X25519" } else { "Ed25519" };
            assert!(okp_import_pkcs8(other, &okp_pkcs8(kind, &seed)).is_err());
        }
        // The DER the WPT fixtures use for the 448 curves (RFC 8410 headers).
        assert_eq!(okp_spki("Ed448", &[0; 57])[..12], [0x30, 0x43, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x71, 0x03, 0x3a, 0x00]);
        assert_eq!(okp_spki("X448", &[0; 56])[..12], [0x30, 0x42, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6f, 0x03, 0x39, 0x00]);
        assert_eq!(okp_pkcs8("Ed448", &[0; 57])[..16], [0x30, 0x47, 2, 1, 0, 0x30, 5, 6, 3, 0x2b, 0x65, 0x71, 4, 0x3b, 4, 0x39]);
        assert_eq!(okp_pkcs8("X448", &[0; 56])[..16], [0x30, 0x46, 2, 1, 0, 0x30, 5, 6, 3, 0x2b, 0x65, 0x6f, 4, 0x3a, 4, 0x38]);
    }

    #[test]
    fn ed448_matches_rfc_8032_vectors() {
        // RFC 8032 7.4: empty message, then one octet with an empty and a "foo" context.
        let cases = [
            ("6c82a562cb808d10d632be89c8513ebf6c929f34ddfa8c9f63c9960ef6e348a3528c8a3fcc2f044e39a3fc5b94492f8f032e7549a20098f95b",
             "5fd7449b59b461fd2ce787ec616ad46a1da1342485a70e1f8a0ea75d80e96778edf124769b46c7061bd6783df1e50f6cd1fa1abeafe8256180",
             "", "",
             "533a37f6bbe457251f023c0d88f976ae2dfb504a843e34d2074fd823d41a591f2b233f034f628281f2fd7a22ddd47d7828c59bd0a21bfd3980ff0d2028d4b18a9df63e006c5d1c2d345b925d8dc00b4104852db99ac5c7cdda8530a113a0f4dbb61149f05a7363268c71d95808ff2e652600"),
            ("c4eab05d357007c632f3dbb48489924d552b08fe0c353a0d4a1f00acda2c463afbea67c5e8d2877c5e3bc397a659949ef8021e954e0a12274e",
             "43ba28f430cdff456ae531545f7ecd0ac834a55d9358c0372bfa0c6c6798c0866aea01eb00742802b8438ea4cb82169c235160627b4c3a9480",
             "03", "",
             "26b8f91727bd62897af15e41eb43c377efb9c610d48f2335cb0bd0087810f4352541b143c4b981b7e18f62de8ccdf633fc1bf037ab7cd779805e0dbcc0aae1cbcee1afb2e027df36bc04dcecbf154336c19f0af7e0a6472905e799f1953d2a0ff3348ab21aa4adafd1d234441cf807c03a00"),
            ("c4eab05d357007c632f3dbb48489924d552b08fe0c353a0d4a1f00acda2c463afbea67c5e8d2877c5e3bc397a659949ef8021e954e0a12274e",
             "43ba28f430cdff456ae531545f7ecd0ac834a55d9358c0372bfa0c6c6798c0866aea01eb00742802b8438ea4cb82169c235160627b4c3a9480",
             "03", "666f6f",
             "d4f8f6131770dd46f40867d6fd5d5055de43541f8c5e35abbcd001b32a89f7d2151f7647f11d8ca2ae279fb842d607217fce6e042f6815ea000c85741de5c8da1144a6a1aba7f96de42505d7a7298524fda538fccbbb754f578c1cad10d54d0d5428407e85dcbc98a49155c13764e66c3c00"),
        ];
        for (seed, public, message, context, signature) in cases {
            let (seed, public, message, context, signature) = (hex(seed), hex(public), hex(message), hex(context), hex(signature));
            assert_eq!(okp_public_of("Ed448", &seed).unwrap(), public);
            let signed = sign_asym("Ed448", "", Hash::Sha256, 0, &seed, &message, &context).unwrap();
            assert_eq!(signed, signature);
            assert!(verify_asym("Ed448", "", Hash::Sha256, 0, &public, &signature, &message, &context).unwrap());
            // A different context, message or signature does not verify; a malformed public key or
            // signature is a plain false, not an error.
            assert!(!verify_asym("Ed448", "", Hash::Sha256, 0, &public, &signature, &message, b"bar").unwrap());
            assert!(!verify_asym("Ed448", "", Hash::Sha256, 0, &public, &signature, b"other", &context).unwrap());
            assert!(!verify_asym("Ed448", "", Hash::Sha256, 0, &public, &signature[1..], &message, &context).unwrap());
            assert!(!verify_asym("Ed448", "", Hash::Sha256, 0, &[0xff; 57], &signature, &message, &context).unwrap());
        }
        // A context of 256 bytes is an OperationError for both operations.
        let seed = [1u8; 57];
        assert!(sign_asym("Ed448", "", Hash::Sha256, 0, &seed, b"m", &[0; 256]).is_err());
        assert!(sign_asym("Ed448", "", Hash::Sha256, 0, &seed, b"m", &[0; 255]).is_ok());
    }

    #[test]
    fn x448_matches_rfc_7748_vectors() {
        // RFC 7748 6.2: Alice's and Bob's keys and their shared secret.
        let alice = hex("9a8f4925d1519f5775cf46b04b5800d4ee9ee8bae8bc5565d498c28dd9c9baf574a9419744897391006382a6f127ab1d9ac2d8c0a598726b");
        let alice_public = hex("9b08f7cc31b7e3e67d22d5aea121074a273bd2b83de09c63faa73d2c22c5d9bbc836647241d953d40c5b12da88120d53177f80e532c41fa0");
        let bob = hex("1c306a7ac2a0e2e0990b294470cba339e6453772b075811d8fad0d1d6927c120bb5ee8972b0d3e21374c9c921b09d1b0366f10b65173992d");
        let bob_public = hex("3eb7a829b0cd20f5bcfc0b599b6feccf6da4627107bdb0d4f345b43027d8b972fc3e34fb4232a13ca706dcb57aec3dae07bdc1c67bf33609");
        let shared = hex("07fff4181ac6cc95ec1c16a94a0f74d12da232ce40a77552281d282bb60c0b56fd2464c335543936521c24403085d59a449a5037514a879d");
        assert_eq!(okp_public_of("X448", &alice).unwrap(), alice_public);
        assert_eq!(okp_public_of("X448", &bob).unwrap(), bob_public);
        assert_eq!(derive_asym("X448", "", &alice, &bob_public).unwrap(), shared);
        assert_eq!(derive_asym("X448", "", &bob, &alice_public).unwrap(), shared);
        // RFC 7748 5.2, first vector.
        let scalar = hex("3d262fddf9ec8e88495266fea19a34d28882acef045104d0d1aae121700a779c984c24f8cdd78fbff44943eba368f54b29259a4f1c600ad3");
        let point = hex("06fce640fa3487bfda5f6cf2d5263f8aad88334cbd07437f020f08f9814dc031ddbdc38c19c6da2583fa5429db94ada18aa7a7fb4ef8a086");
        let expected = hex("ce3e4ff95a60dc6697da1db1d85e6afbdf79b50a2412d7546d5f239fe14fbaadeb445fc66a01b0779d98223961111e21766282f73dd96b6f");
        assert_eq!(derive_asym("X448", "", &scalar, &point).unwrap(), expected);
    }

    #[test]
    fn x448_small_order_points_have_no_shared_secret() {
        // RFC 7748 6.2: u = 0, 1 and p - 1, and the non-canonical encodings p and p + 1 (= 0 and 1 mod p), all give zeros.
        let private = [7u8; 56];
        let mut one = vec![0u8; 56];
        one[0] = 1;
        // p = 2^448 - 2^224 - 1, little endian: every byte 0xff except byte 28.
        let mut p = vec![0xffu8; 56];
        p[28] = 0xfe;
        let mut p_minus_1 = p.clone();
        p_minus_1[0] = 0xfe;
        // p + 1 = 2^448 - 2^224: the low 28 bytes are zero.
        let mut p_plus_1 = vec![0xffu8; 56];
        p_plus_1[..28].fill(0);
        for point in [vec![0u8; 56], one, p_minus_1, p, p_plus_1] {
            assert!(derive_asym("X448", "", &private, &point).is_err());
        }
        assert!(derive_asym("X448", "", &private, &[1; 55]).is_err());
    }

    #[test]
    fn rsa_signatures_and_oaep_round_trip() {
        let key = RsaPrivateKey::generate(1024, &[1, 0, 1]).unwrap();
        let private = key.to_pkcs8().unwrap();
        let public = key.public().to_spki().unwrap();
        for scheme in ["PKCS1", "PSS"] {
            let signature = sign_asym(scheme, "", Hash::Sha256, 32, &private, b"data", b"").unwrap();
            assert!(verify_asym(scheme, "", Hash::Sha256, 32, &public, &signature, b"data", b"").unwrap());
            assert!(!verify_asym(scheme, "", Hash::Sha256, 32, &public, &signature, b"datum", b"").unwrap());
        }
        let c = rsa_oaep(true, Hash::Sha1, b"label", &public, b"secret").unwrap();
        assert_eq!(rsa_oaep(false, Hash::Sha1, b"label", &private, &c).unwrap(), b"secret");
        // A public key where a private key belongs (and the reverse) is a DataError.
        assert!(sign_asym("PKCS1", "", Hash::Sha256, 0, &public, b"data", b"").is_err());
        assert!(rsa_oaep(true, Hash::Sha1, b"", &private, b"secret").is_err());
    }
}
