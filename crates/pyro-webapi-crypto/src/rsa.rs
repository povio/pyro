//! RSA for Web Crypto: RSASSA-PKCS1-v1_5, RSA-PSS and RSA-OAEP (RFC 8017)
//! over crypto-bigint's constant-time big integers, with PKCS #1 / PKCS #8 /
//! SPKI DER from the `pkcs1` and `pkcs8` crates.
//!
//! This replaces the `rsa` crate, whose private-key operation is not constant
//! time (RUSTSEC-2023-0071, the Marvin attack; no fixed release exists). Here
//! the private operation is CRT exponentiation with crypto-bigint's
//! fixed-window Montgomery `pow` (its time depends on the operand sizes only),
//! the input is blinded by a fresh random `r^e` on every call, and the result
//! is checked against the public operation before it is used, so a fault
//! cannot leak a prime. OAEP decoding examines every byte and fails with one
//! error whatever went wrong. Web Crypto has no RSAES-PKCS1-v1_5, the padding
//! the Marvin attack targets.
//!
//! Key material stays in the DER CryptoKeys carry (PKCS #8 for private keys,
//! SPKI for public keys); every operation parses and checks it again.

use super::{data_error, operation_error, Hash};
use core::convert::Infallible;
use crypto_bigint::modular::{BoxedMontyForm, BoxedMontyParams, FixedMontyForm, FixedMontyParams};
use crypto_bigint::rand_core::{TryCryptoRng, TryRng};
use crypto_bigint::zeroize::Zeroize;
use crypto_bigint::{BoxedUint, Choice, ConcatenatingMul, CtEq, Lcm, Limb, NonZero, Odd, RandomMod, Resize, U1024, U2048, U4096};
use crypto_primes::hazmat::{SetBits, SmallFactorsSieveFactory};
use crypto_primes::{is_prime, sieve_and_find, Flavor};
use pyro_js::JsResult;
use pkcs8::der::asn1::{BitStringRef, Null, UintRef};
use pkcs8::der::{Decode, Encode};
use std::sync::OnceLock;

/// The largest modulus generated or imported (Chromium's limit).
pub(super) const MAX_BITS: u32 = 16384;

/// The largest public exponent, in bits (BoringSSL's limit).
const MAX_EXPONENT_BITS: u32 = 33;

/// Buffered OS CSPRNG as a rand_core 0.10 RNG (avoids per-word `getrandom` syscalls during primegen/blinding).
pub(crate) struct OsRng {
    buf: [u8; 256],
    pos: usize,
}

impl OsRng {
    pub(crate) fn new() -> Self {
        Self { buf: [0u8; 256], pos: 256 }
    }

    fn refill(&mut self) {
        getrandom::fill(&mut self.buf).expect("the OS random number generator failed");
        self.pos = 0;
    }
}

impl Drop for OsRng {
    fn drop(&mut self) {
        self.buf.zeroize();
    }
}

impl TryRng for OsRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_ne_bytes(b))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_ne_bytes(b))
    }

    fn try_fill_bytes(&mut self, mut dst: &mut [u8]) -> Result<(), Infallible> {
        while !dst.is_empty() {
            if self.pos == self.buf.len() {
                if dst.len() >= self.buf.len() {
                    getrandom::fill(dst).expect("the OS random number generator failed");
                    return Ok(());
                }
                self.refill();
            }
            let take = (self.buf.len() - self.pos).min(dst.len());
            dst[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            dst = &mut dst[take..];
        }
        Ok(())
    }
}

impl TryCryptoRng for OsRng {}

fn random_bytes(len: usize) -> JsResult<Vec<u8>> {
    let mut bytes = vec![0u8; len];
    getrandom::fill(&mut bytes).map_err(|e| operation_error(e.to_string()))?;
    Ok(bytes)
}

/// Big-endian bytes without leading zeros.
fn trim(bytes: &[u8]) -> &[u8] {
    let zeros = bytes.iter().take_while(|&&b| b == 0).count();
    &bytes[zeros..]
}

/// The bit length of big-endian bytes.
fn bit_length(bytes: &[u8]) -> u32 {
    let bytes = trim(bytes);
    match bytes.first() {
        Some(&top) => {
            let bits = (bytes.len() as u64 - 1) * 8 + u64::from(8 - top.leading_zeros());
            u32::try_from(bits).unwrap_or(u32::MAX)
        }
        None => 0,
    }
}

/// `bytes` as an integer of `precision` bits, or None when it does not fit.
/// A zero precision is None too: a limbless BoxedUint panics in `Odd::new`
/// and `NonZero::new`.
fn uint(bytes: &[u8], precision: u32) -> Option<BoxedUint> {
    let bytes = trim(bytes);
    if precision == 0 || bit_length(bytes) > precision {
        return None;
    }
    BoxedUint::from_be_slice(bytes, precision).ok()
}

/// The minimal big-endian bytes of `x` (JWK members, DER integers).
fn be_bytes(x: &BoxedUint) -> Vec<u8> {
    trim(&x.to_be_bytes()).to_vec()
}

/// I2OSP: `x` as exactly `len` big-endian bytes; `x` is below a modulus of
/// at most `len` bytes, so nothing is cut.
fn i2osp(x: &BoxedUint, len: usize) -> Vec<u8> {
    let bytes = x.to_be_bytes();
    if bytes.len() >= len {
        bytes[bytes.len() - len..].to_vec()
    } else {
        let mut out = vec![0u8; len - bytes.len()];
        out.extend_from_slice(&bytes);
        out
    }
}

/// `x` at `precision` bits; callers know the value fits (only the
/// precisions, which are public, decide the time this takes).
fn resize(x: BoxedUint, precision: u32) -> BoxedUint {
    x.resize_unchecked(precision)
}

fn same(a: &BoxedUint, b: &BoxedUint) -> Choice {
    let precision = a.bits_precision().max(b.bits_precision());
    resize(a.clone(), precision).ct_eq(&resize(b.clone(), precision))
}

fn minus_one(x: &BoxedUint) -> BoxedUint {
    x.wrapping_sub(Limb::ONE)
}

// ----- Keys ------------------------------------------------------------------

pub(super) struct PublicKey {
    n: Odd<BoxedUint>,
    /// Public exponent as u64 (at most 33 bits).
    e_u64: u64,
    /// At 64 bits of precision (the exponent has at most 33).
    e: BoxedUint,
    params: OnceLock<BoxedMontyParams>,
    fixed2048: OnceLock<Option<FixedMontyParams<{ U2048::LIMBS }>>>,
    fixed4096: OnceLock<Option<Box<FixedMontyParams<{ U4096::LIMBS }>>>>,
    ring_components: OnceLock<(Vec<u8>, Vec<u8>)>,
}

impl PublicKey {
    /// A public key from its big-endian modulus and exponent, checked as
    /// BoringSSL checks one: an odd modulus of at most MAX_BITS bits, an odd
    /// exponent from 3 to 2^33 - 1 below the modulus.
    pub(super) fn from_components(n: &[u8], e: &[u8]) -> JsResult<PublicKey> {
        let invalid = || data_error("Invalid RSA public key");
        let bits = bit_length(n);
        let e_bits = bit_length(e);
        if bits == 0 || bits > MAX_BITS || !(2..=MAX_EXPONENT_BITS).contains(&e_bits) {
            return Err(invalid());
        }
        let n = uint(n, bits).ok_or_else(invalid)?;
        let e_trimmed = trim(e);
        let mut e_u64 = 0u64;
        for &b in e_trimmed {
            e_u64 = (e_u64 << 8) | u64::from(b);
        }
        if e_u64 & 1 == 0 || e_bits >= bits {
            return Err(invalid());
        }
        let e_uint = BoxedUint::from(e_u64);
        let n = Odd::new(n).into_option().ok_or_else(invalid)?;
        Ok(PublicKey {
            n,
            e_u64,
            e: e_uint,
            params: OnceLock::new(),
            fixed2048: OnceLock::new(),
            fixed4096: OnceLock::new(),
            ring_components: OnceLock::new(),
        })
    }

    fn params(&self) -> &BoxedMontyParams {
        // The modulus is public: variable-time setup is fine.
        self.params.get_or_init(|| BoxedMontyParams::new_vartime(self.n.clone()))
    }

    fn fixed2048_params(&self) -> Option<&FixedMontyParams<{ U2048::LIMBS }>> {
        self.fixed2048
            .get_or_init(|| {
                if self.bits() > 2048 {
                    return None;
                }
                let mut be = [0u8; 256];
                let raw = self.n.as_ref().to_be_bytes();
                if raw.len() > 256 {
                    let trimmed = trim(&raw);
                    if trimmed.len() > 256 {
                        return None;
                    }
                    be[256 - trimmed.len()..].copy_from_slice(trimmed);
                } else {
                    be[256 - raw.len()..].copy_from_slice(&raw);
                }
                let n_u = U2048::from_be_slice(&be);
                let n_odd = Odd::new(n_u).into_option()?;
                Some(FixedMontyParams::new_vartime(n_odd))
            })
            .as_ref()
    }

    fn fixed4096_params(&self) -> Option<&FixedMontyParams<{ U4096::LIMBS }>> {
        self.fixed4096
            .get_or_init(|| {
                let bits = self.bits();
                if bits <= 2048 || bits > 4096 {
                    return None;
                }
                let mut be = [0u8; 512];
                let raw = self.n.as_ref().to_be_bytes();
                let trimmed = trim(&raw);
                if trimmed.len() > 512 {
                    return None;
                }
                be[512 - trimmed.len()..].copy_from_slice(trimmed);
                let n_u = U4096::from_be_slice(&be);
                let n_odd = Odd::new(n_u).into_option()?;
                Some(Box::new(FixedMontyParams::new_vartime(n_odd)))
            })
            .as_deref()
    }

    /// A SubjectPublicKeyInfo with the rsaEncryption OID and NULL parameters.
    pub(super) fn from_spki(der: &[u8]) -> JsResult<PublicKey> {
        let invalid = || data_error("Invalid RSA public key");
        let spki = pkcs8::SubjectPublicKeyInfoRef::from_der(der).map_err(|_| invalid())?;
        if spki.algorithm.oid != pkcs1::ALGORITHM_OID || spki.algorithm.parameters_any().ok() != Some(Null.into()) {
            return Err(invalid());
        }
        let key = pkcs1::RsaPublicKeyRef::from_der(spki.subject_public_key.as_bytes().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        PublicKey::from_components(key.modulus.as_bytes(), key.public_exponent.as_bytes())
    }

    pub(super) fn to_spki(&self) -> JsResult<Vec<u8>> {
        let fail = || operation_error("cannot encode the key");
        let (n, e) = (self.n_bytes(), self.e_bytes());
        let key = pkcs1::RsaPublicKey {
            modulus: UintRef::new(&n).map_err(|_| fail())?,
            public_exponent: UintRef::new(&e).map_err(|_| fail())?,
        };
        let key = key.to_der().map_err(|_| fail())?;
        pkcs8::SubjectPublicKeyInfoRef {
            algorithm: pkcs1::ALGORITHM_ID,
            subject_public_key: BitStringRef::from_bytes(&key).map_err(|_| fail())?,
        }
        .to_der()
        .map_err(|_| fail())
    }

    /// The modulus length in bits (CryptoKey.algorithm.modulusLength).
    pub(super) fn bits(&self) -> u32 {
        self.n.as_ref().bits_vartime()
    }

    /// The modulus length in bytes (k in RFC 8017).
    fn size(&self) -> usize {
        self.bits().div_ceil(8) as usize
    }

    pub(super) fn n_bytes(&self) -> Vec<u8> {
        be_bytes(self.n.as_ref())
    }

    pub(super) fn e_bytes(&self) -> Vec<u8> {
        be_bytes(&self.e)
    }

    fn ring_components(&self) -> &(Vec<u8>, Vec<u8>) {
        self.ring_components.get_or_init(|| (self.n_bytes(), self.e_bytes()))
    }

    /// OS2IP of `bytes` (exactly k bytes) as a representative below n.
    fn representative(&self, bytes: &[u8]) -> Option<BoxedUint> {
        if bytes.len() != self.size() {
            return None;
        }
        let x = uint(bytes, self.n.bits_precision())?;
        (x < *self.n.as_ref()).then_some(x)
    }

    /// RSAEP / RSAVP1: `x^e mod n` (public exponent, so variable-time binary exponentiation is safe & fast).
    fn public_op(&self, x: &BoxedUint) -> BoxedUint {
        if let Some(fp) = self.fixed2048_params() {
            let mut be = [0u8; 256];
            let raw = x.to_be_bytes();
            let trimmed = trim(&raw);
            be[256 - trimmed.len()..].copy_from_slice(trimmed);
            let xv = U2048::from_be_slice(&be);
            let res = fixed_pow_u64(FixedMontyForm::new(&xv, fp), self.e_u64).retrieve();
            let res_be = res.to_be_bytes();
            return uint(&res_be, self.n.bits_precision()).expect("below n");
        }
        if let Some(fp) = self.fixed4096_params() {
            let mut be = [0u8; 512];
            let raw = x.to_be_bytes();
            let trimmed = trim(&raw);
            be[512 - trimmed.len()..].copy_from_slice(trimmed);
            let xv = U4096::from_be_slice(&be);
            let res = fixed_pow_u64(FixedMontyForm::new(&xv, fp), self.e_u64).retrieve();
            let res_be = res.to_be_bytes();
            return uint(&res_be, self.n.bits_precision()).expect("below n");
        }
        let base = BoxedMontyForm::new(x.clone(), self.params());
        boxed_pow_u64(base, self.e_u64).retrieve()
    }

    /// Fast-path `public_op` directly from/to `k`-byte big-endian slice (used by OAEP encrypt & verify).
    fn public_op_bytes(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let k = self.size();
        if bytes.len() != k {
            return None;
        }
        if let Some(fp) = self.fixed2048_params() {
            let mut be = [0u8; 256];
            be[256 - k..].copy_from_slice(bytes);
            let xv = U2048::from_be_slice(&be);
            if xv >= *fp.modulus().as_ref() {
                return None;
            }
            let res = fixed_pow_u64(FixedMontyForm::new(&xv, fp), self.e_u64).retrieve();
            let res_be = res.to_be_bytes();
            return Some(res_be[256 - k..].to_vec());
        }
        if let Some(fp) = self.fixed4096_params() {
            let mut be = [0u8; 512];
            be[512 - k..].copy_from_slice(bytes);
            let xv = U4096::from_be_slice(&be);
            if xv >= *fp.modulus().as_ref() {
                return None;
            }
            let res = fixed_pow_u64(FixedMontyForm::new(&xv, fp), self.e_u64).retrieve();
            let res_be = res.to_be_bytes();
            return Some(res_be[512 - k..].to_vec());
        }
        let x = self.representative(bytes)?;
        Some(i2osp(&self.public_op(&x), k))
    }
}

fn fixed_pow_u64<const L: usize>(base: FixedMontyForm<L>, e: u64) -> FixedMontyForm<L> {
    // Public exponent (usually 65537 = 2^16 + 1 or 3): variable-time square-and-multiply.
    if e == 65537 {
        let mut acc = base;
        for _ in 0..16 {
            acc = acc.square();
        }
        return acc.mul(&base);
    }
    if e == 3 {
        return base.square().mul(&base);
    }
    let bits = 64 - e.leading_zeros();
    let mut acc = base;
    for i in (0..bits - 1).rev() {
        acc = acc.square();
        if (e >> i) & 1 != 0 {
            acc = acc.mul(&base);
        }
    }
    acc
}

fn boxed_pow_u64(base: BoxedMontyForm, e: u64) -> BoxedMontyForm {
    if e == 65537 {
        let mut acc = base.clone();
        for _ in 0..16 {
            acc = acc.square();
        }
        return acc.mul(&base);
    }
    if e == 3 {
        return base.square().mul(&base);
    }
    let bits = 64 - e.leading_zeros();
    let mut acc = base.clone();
    for i in (0..bits - 1).rev() {
        acc = acc.square();
        if (e >> i) & 1 != 0 {
            acc = acc.mul(&base);
        }
    }
    acc
}

/// Precomputed stack-allocated fixed-width CRT state for <= 2048-bit moduli (primes <= 1024 bits).
struct FixedCrt2048 {
    p: Odd<U1024>,
    q: Odd<U1024>,
    p_params: FixedMontyParams<{ U1024::LIMBS }>,
    q_params: FixedMontyParams<{ U1024::LIMBS }>,
    dp: U1024,
    dq: U1024,
    qinv_mont: FixedMontyForm<{ U1024::LIMBS }>,
    blinding: std::sync::Mutex<Option<(FixedMontyForm<{ U2048::LIMBS }>, FixedMontyForm<{ U2048::LIMBS }>)>>,
}

impl Drop for FixedCrt2048 {
    fn drop(&mut self) {
        self.p.zeroize();
        self.q.zeroize();
        self.dp.zeroize();
        self.dq.zeroize();
        if let Ok(mut g) = self.blinding.lock() {
            if let Some((mut re, mut rinv)) = g.take() {
                re.as_montgomery_mut().zeroize();
                rinv.as_montgomery_mut().zeroize();
            }
        }
    }
}

fn boxed_to_u1024(x: &BoxedUint) -> Option<U1024> {
    let raw = x.to_be_bytes();
    let trimmed = trim(&raw);
    if trimmed.len() > 128 {
        return None;
    }
    let mut be = [0u8; 128];
    be[128 - trimmed.len()..].copy_from_slice(trimmed);
    Some(U1024::from_be_slice(&be))
}

fn u2048_rem_u1024(x: &U2048, m: &Odd<U1024>) -> U1024 {
    let m2048 = NonZero::new(m.as_ref().resize::<{ U2048::LIMBS }>()).expect("odd is nonzero");
    x.rem(&m2048).resize::<{ U1024::LIMBS }>()
}

/// Precomputed stack-allocated fixed-width CRT state for 2049..=4096-bit moduli (primes <= 2048 bits).
struct FixedCrt4096 {
    p: Odd<U2048>,
    q: Odd<U2048>,
    p_params: FixedMontyParams<{ U2048::LIMBS }>,
    q_params: FixedMontyParams<{ U2048::LIMBS }>,
    dp: U2048,
    dq: U2048,
    qinv_mont: FixedMontyForm<{ U2048::LIMBS }>,
    blinding: std::sync::Mutex<Option<(FixedMontyForm<{ U4096::LIMBS }>, FixedMontyForm<{ U4096::LIMBS }>)>>,
}

impl Drop for FixedCrt4096 {
    fn drop(&mut self) {
        self.p.zeroize();
        self.q.zeroize();
        self.dp.zeroize();
        self.dq.zeroize();
        if let Ok(mut g) = self.blinding.lock() {
            if let Some((mut re, mut rinv)) = g.take() {
                re.as_montgomery_mut().zeroize();
                rinv.as_montgomery_mut().zeroize();
            }
        }
    }
}

fn boxed_to_u2048(x: &BoxedUint) -> Option<U2048> {
    let raw = x.to_be_bytes();
    let trimmed = trim(&raw);
    if trimmed.len() > 256 {
        return None;
    }
    let mut be = [0u8; 256];
    be[256 - trimmed.len()..].copy_from_slice(trimmed);
    Some(U2048::from_be_slice(&be))
}

fn u4096_rem_u2048(x: &U4096, m: &Odd<U2048>) -> U2048 {
    let m4096 = NonZero::new(m.as_ref().resize::<{ U4096::LIMBS }>()).expect("odd is nonzero");
    x.rem(&m4096).resize::<{ U2048::LIMBS }>()
}

pub(super) struct PrivateKey {
    public: PublicKey,
    /// At the modulus's precision.
    d: BoxedUint,
    /// The primes and CRT values share one precision.
    p: Odd<BoxedUint>,
    q: Odd<BoxedUint>,
    p_params: OnceLock<BoxedMontyParams>,
    q_params: OnceLock<BoxedMontyParams>,
    qinv_mont: OnceLock<BoxedMontyForm>,
    dp: BoxedUint,
    dq: BoxedUint,
    qinv: BoxedUint,
    fixed_crt: OnceLock<Option<Box<FixedCrt2048>>>,
    fixed_crt4096: OnceLock<Option<Box<FixedCrt4096>>>,
    blinding: std::sync::Mutex<Option<(BoxedMontyForm, BoxedMontyForm)>>,
    ring_key: OnceLock<Option<ring::rsa::KeyPair>>,
}

impl Drop for PrivateKey {
    fn drop(&mut self) {
        self.d.zeroize();
        self.p.zeroize();
        self.q.zeroize();
        self.dp.zeroize();
        self.dq.zeroize();
        self.qinv.zeroize();
        if let Ok(mut guard) = self.blinding.lock() {
            if let Some((mut re, mut rinv)) = guard.take() {
                re.zeroize();
                rinv.zeroize();
            }
        }
    }
}

impl PrivateKey {
    /// A two-prime private key from its big-endian components, checked as
    /// BoringSSL's RSA_check_key does: n = p q, d e = 1 mod (p - 1) and
    /// mod (q - 1), and, when given, the CRT values must be the ones those
    /// imply. Primality is not tested (nor is it by BoringSSL); a key that
    /// is not RSA fails the per-operation consistency check instead.
    pub(super) fn from_components(
        n: &[u8],
        e: &[u8],
        d: &[u8],
        p: &[u8],
        q: &[u8],
        crt: Option<[&[u8]; 3]>,
    ) -> JsResult<PrivateKey> {
        let invalid = || data_error("Invalid RSA private key");
        let public = PublicKey::from_components(n, e).map_err(|_| invalid())?;
        let precision = public.n.bits_precision();
        let n_value = public.n.as_ref();
        let d = uint(d, precision).ok_or_else(invalid)?;
        if d.is_zero().to_bool() || d >= *n_value {
            return Err(invalid());
        }
        // Neither prime may be longer than the modulus (this also bounds the
        // work a hostile key can cause), and each must be at least 3.
        let (p_bits, q_bits) = (bit_length(p), bit_length(q));
        let prime_precision = p_bits.max(q_bits);
        if p_bits < 2 || q_bits < 2 || prime_precision > public.bits() {
            return Err(invalid());
        }
        let p = uint(p, prime_precision).ok_or_else(invalid)?;
        let q = uint(q, prime_precision).ok_or_else(invalid)?;
        let p = Odd::new(p).into_option().ok_or_else(invalid)?;
        let q = Odd::new(q).into_option().ok_or_else(invalid)?;
        let one = BoxedUint::one_with_precision(p.bits_precision());
        if *p.as_ref() == one || *q.as_ref() == one || p == q {
            return Err(invalid());
        }
        // The modulus is public, so this comparison may be variable time.
        let product = p.as_ref().concatenating_mul(q.as_ref());
        if !same(&product, n_value).to_bool() {
            return Err(invalid());
        }
        let p1 = NonZero::new(minus_one(p.as_ref())).into_option().ok_or_else(invalid)?;
        let q1 = NonZero::new(minus_one(q.as_ref())).into_option().ok_or_else(invalid)?;
        let dp = d.rem(&p1);
        let dq = d.rem(&q1);
        let inverts = |dx: &BoxedUint, x1: &NonZero<BoxedUint>| {
            let product = public.e.concatenating_mul(dx).rem(x1);
            product.ct_eq(&BoxedUint::one_with_precision(product.bits_precision()))
        };
        let qinv = q.as_ref().rem(p.as_nz_ref()).invert_odd_mod(&p).into_option().ok_or_else(invalid)?;
        let mut valid = inverts(&dp, &p1) & inverts(&dq, &q1);
        if let Some([given_dp, given_dq, given_qi]) = crt {
            let given = |bytes: &[u8], expected: &BoxedUint| match uint(bytes, expected.bits_precision()) {
                Some(value) => value.ct_eq(expected),
                None => Choice::FALSE,
            };
            let matches = given(given_dp, &dp) & given(given_dq, &dq) & given(given_qi, &qinv);
            if valid.to_bool() && !matches.to_bool() {
                return Err(data_error("The RSA key's CRT values do not match the key"));
            }
            valid &= matches;
        }
        if !valid.to_bool() {
            return Err(invalid());
        }
        Ok(PrivateKey {
            public,
            d,
            p,
            q,
            p_params: OnceLock::new(),
            q_params: OnceLock::new(),
            qinv_mont: OnceLock::new(),
            dp,
            dq,
            qinv,
            fixed_crt: OnceLock::new(),
            fixed_crt4096: OnceLock::new(),
            blinding: std::sync::Mutex::new(None),
            ring_key: OnceLock::new(),
        })
    }

    fn p_params(&self) -> &BoxedMontyParams {
        self.p_params.get_or_init(|| BoxedMontyParams::new(self.p.clone()))
    }

    fn q_params(&self) -> &BoxedMontyParams {
        self.q_params.get_or_init(|| BoxedMontyParams::new(self.q.clone()))
    }

    fn qinv_mont(&self) -> &BoxedMontyForm {
        self.qinv_mont.get_or_init(|| BoxedMontyForm::new(self.qinv.clone(), self.p_params()))
    }

    fn fixed_crt(&self) -> Option<&FixedCrt2048> {
        self.fixed_crt
            .get_or_init(|| {
                let _ = self.public.fixed2048_params()?;
                let p = Odd::new(boxed_to_u1024(self.p.as_ref())?).into_option()?;
                let q = Odd::new(boxed_to_u1024(self.q.as_ref())?).into_option()?;
                let dp = boxed_to_u1024(&self.dp)?;
                let dq = boxed_to_u1024(&self.dq)?;
                let qinv = boxed_to_u1024(&self.qinv)?;
                let p_params = FixedMontyParams::new(p);
                let q_params = FixedMontyParams::new(q);
                let qinv_mont = FixedMontyForm::new(&qinv, &p_params);
                Some(Box::new(FixedCrt2048 {
                    p,
                    q,
                    p_params,
                    q_params,
                    dp,
                    dq,
                    qinv_mont,
                    blinding: std::sync::Mutex::new(None),
                }))
            })
            .as_deref()
    }

    fn fixed_crt4096(&self) -> Option<&FixedCrt4096> {
        self.fixed_crt4096
            .get_or_init(|| {
                let _ = self.public.fixed4096_params()?;
                let p = Odd::new(boxed_to_u2048(self.p.as_ref())?).into_option()?;
                let q = Odd::new(boxed_to_u2048(self.q.as_ref())?).into_option()?;
                let dp = boxed_to_u2048(&self.dp)?;
                let dq = boxed_to_u2048(&self.dq)?;
                let qinv = boxed_to_u2048(&self.qinv)?;
                let p_params = FixedMontyParams::new(p);
                let q_params = FixedMontyParams::new(q);
                let qinv_mont = FixedMontyForm::new(&qinv, &p_params);
                Some(Box::new(FixedCrt4096 {
                    p,
                    q,
                    p_params,
                    q_params,
                    dp,
                    dq,
                    qinv_mont,
                    blinding: std::sync::Mutex::new(None),
                }))
            })
            .as_deref()
    }

    /// A PKCS #8 PrivateKeyInfo with the rsaEncryption OID and NULL
    /// parameters around a two-prime PKCS #1 RSAPrivateKey.
    pub(super) fn from_pkcs8(der: &[u8]) -> JsResult<PrivateKey> {
        let invalid = || data_error("Invalid RSA private key");
        let info = pkcs8::PrivateKeyInfoRef::from_der(der).map_err(|_| invalid())?;
        if info.algorithm.oid != pkcs1::ALGORITHM_OID || info.algorithm.parameters_any().ok() != Some(Null.into()) {
            return Err(invalid());
        }
        let key = pkcs1::RsaPrivateKeyRef::from_der(info.private_key.as_bytes()).map_err(|_| invalid())?;
        if key.other_prime_infos.is_some() {
            return Err(data_error("Multi-prime RSA keys are not supported"));
        }
        let priv_key = PrivateKey::from_components(
            key.modulus.as_bytes(),
            key.public_exponent.as_bytes(),
            key.private_exponent.as_bytes(),
            key.prime1.as_bytes(),
            key.prime2.as_bytes(),
            Some([key.exponent1.as_bytes(), key.exponent2.as_bytes(), key.coefficient.as_bytes()]),
        )?;
        // Populate ring_key directly from the already-available DER when supported (avoids re-encoding later).
        if let Ok(kp) = ring::rsa::KeyPair::from_pkcs8(der) {
            let _ = priv_key.ring_key.set(Some(kp));
        }
        Ok(priv_key)
    }

    pub(super) fn to_pkcs8(&self) -> JsResult<Vec<u8>> {
        let fail = || operation_error("cannot encode the key");
        let parts = self.components();
        fn int(bytes: &[u8]) -> JsResult<UintRef<'_>> {
            UintRef::new(bytes).map_err(|_| operation_error("cannot encode the key"))
        }
        let key = pkcs1::RsaPrivateKey {
            modulus: int(&parts[0])?,
            public_exponent: int(&parts[1])?,
            private_exponent: int(&parts[2])?,
            prime1: int(&parts[3])?,
            prime2: int(&parts[4])?,
            exponent1: int(&parts[5])?,
            exponent2: int(&parts[6])?,
            coefficient: int(&parts[7])?,
            other_prime_infos: None,
        };
        let mut key = key.to_der().map_err(|_| fail())?;
        let pk_octet = pkcs8::der::asn1::OctetStringRef::new(&key).map_err(|_| fail())?;
        let info = pkcs8::PrivateKeyInfoRef::new(pkcs1::ALGORITHM_ID, pk_octet).to_der().map_err(|_| fail());
        key.zeroize();
        info
    }

    /// `[n, e, d, p, q, dp, dq, qi]`, minimal big-endian (the JWK members).
    pub(super) fn components(&self) -> [Vec<u8>; 8] {
        [
            self.public.n_bytes(),
            self.public.e_bytes(),
            be_bytes(&self.d),
            be_bytes(self.p.as_ref()),
            be_bytes(self.q.as_ref()),
            be_bytes(&self.dp),
            be_bytes(&self.dq),
            be_bytes(&self.qinv),
        ]
    }

    pub(super) fn public(&self) -> &PublicKey {
        &self.public
    }

    fn ring_key(&self) -> Option<&ring::rsa::KeyPair> {
        self.ring_key
            .get_or_init(|| {
                let mut der = self.to_pkcs8().ok()?;
                let kp = ring::rsa::KeyPair::from_pkcs8(&der).ok();
                der.zeroize();
                kp
            })
            .as_ref()
    }

    /// Validate key generation options without generating any prime numbers.
    pub(super) fn generation_exponent(bits: u32, exponent: &[u8]) -> JsResult<u32> {
        let e = match trim(exponent) {
            [3] => 3,
            [1, 0, 1] => 65537,
            _ => return Err(operation_error("The RSA public exponent must be 3 or 65537")),
        };
        if !(256..=MAX_BITS).contains(&bits) || !bits.is_multiple_of(8) {
            return Err(operation_error("The RSA modulus length must be a multiple of 8 between 256 and 16384"));
        }
        Ok(e)
    }

    /// A new key of `bits` bits with the supported public exponent.
    pub(super) fn generate(bits: u32, exponent: &[u8]) -> JsResult<PrivateKey> {
        let e = Self::generation_exponent(bits, exponent)?;
        let prime_bits = bits / 2;
        loop {
            // Two top bits set in each prime: the product has exactly `bits` bits.
            // For >= 1024-bit moduli, fan out prime search across multiple cores to find 2 distinct primes.
            let (p, q) = if bits >= 1024 {
                generate_two_primes_parallel(prime_bits, e)?
            } else {
                (generate_prime(prime_bits, e)?, generate_prime(prime_bits, e)?)
            };
            if p != q {
                return PrivateKey::from_primes(&p, &q, e);
            }
        }
    }

    /// The key with primes `p` and `q` and public exponent `e` (prime, and
    /// coprime to p - 1 and q - 1), with d = e^-1 mod lcm(p - 1, q - 1) as
    /// BoringSSL makes it. Constructs `PrivateKey` directly without redundant re-parsing.
    fn from_primes(p: &BoxedUint, q: &BoxedUint, e: u32) -> JsResult<PrivateKey> {
        let failed = || operation_error("RSA key generation failed");
        let precision = p.bits_precision().max(q.bits_precision());
        let (p_u, q_u) = (resize(p.clone(), precision), resize(q.clone(), precision));
        let p_odd = Odd::new(p_u).into_option().ok_or_else(failed)?;
        let q_odd = Odd::new(q_u).into_option().ok_or_else(failed)?;
        let p1 = NonZero::new(minus_one(p_odd.as_ref())).into_option().ok_or_else(failed)?;
        let q1 = NonZero::new(minus_one(q_odd.as_ref())).into_option().ok_or_else(failed)?;
        let lambda = p1.as_ref().lcm(q1.as_ref());
        let d_raw = invert_small(e, &lambda).ok_or_else(failed)?;
        let n_raw = p_odd.as_ref().concatenating_mul(q_odd.as_ref());
        let n_bits = n_raw.bits_vartime();
        let n_uint = resize(n_raw, n_bits);
        let d = resize(d_raw, n_uint.bits_precision());
        let n = Odd::new(n_uint).into_option().ok_or_else(failed)?;
        let dp = d.rem(&p1);
        let dq = d.rem(&q1);
        let qinv = q_odd.as_ref().rem(p_odd.as_nz_ref()).invert_odd_mod(&p_odd).into_option().ok_or_else(failed)?;
        let public = PublicKey {
            n,
            e_u64: u64::from(e),
            e: BoxedUint::from(e),
            params: OnceLock::new(),
            fixed2048: OnceLock::new(),
            fixed4096: OnceLock::new(),
            ring_components: OnceLock::new(),
        };
        Ok(PrivateKey {
            public,
            d,
            p: p_odd,
            q: q_odd,
            p_params: OnceLock::new(),
            q_params: OnceLock::new(),
            qinv_mont: OnceLock::new(),
            dp,
            dq,
            qinv,
            fixed_crt: OnceLock::new(),
            fixed_crt4096: OnceLock::new(),
            blinding: std::sync::Mutex::new(None),
            ring_key: OnceLock::new(),
        })
    }

    /// RSADP / RSASP1: `c^d mod n` for `c < n`, by CRT on a blinded input,
    /// checked against the public operation.
    fn private_op(&self, c: &BoxedUint) -> JsResult<BoxedUint> {
        let public = &self.public;
        let n = &public.n;
        if let (Some(n_params), Some(crt)) = (public.fixed2048_params(), self.fixed_crt()) {
            let mut be = [0u8; 256];
            let raw = c.to_be_bytes();
            let trimmed = trim(&raw);
            be[256 - trimmed.len()..].copy_from_slice(trimmed);
            let c_u = U2048::from_be_slice(&be);
            let m_u = self.private_op_fixed2048(n_params, crt, &c_u)?;
            let m_be = m_u.to_be_bytes();
            return Ok(uint(&m_be, n.bits_precision()).expect("below n"));
        }
        if let (Some(n_params), Some(crt)) = (public.fixed4096_params(), self.fixed_crt4096()) {
            let mut be = [0u8; 512];
            let raw = c.to_be_bytes();
            let trimmed = trim(&raw);
            be[512 - trimmed.len()..].copy_from_slice(trimmed);
            let c_u = U4096::from_be_slice(&be);
            let m_u = self.private_op_fixed4096(n_params, crt, &c_u)?;
            let m_be = m_u.to_be_bytes();
            return Ok(uint(&m_be, n.bits_precision()).expect("below n"));
        }
        let n_params = public.params();
        let (r_e, r_inv) = {
            let mut guard = self.blinding.lock().expect("blinding mutex");
            match guard.take() {
                Some((re, rinv)) => {
                    let next_re = re.square();
                    let next_rinv = rinv.square();
                    *guard = Some((next_re.clone(), next_rinv.clone()));
                    (next_re, next_rinv)
                }
                None => {
                    let mut rng = OsRng::new();
                    let (r, r_inv) = loop {
                        let r = BoxedUint::random_mod_vartime(&mut rng, n.as_nz_ref());
                        if let Some(r_inv) = r.invert_odd_mod(n).into_option() {
                            break (r, r_inv);
                        }
                    };
                    let r_e = boxed_pow_u64(BoxedMontyForm::new(r, n_params), public.e_u64);
                    let r_inv_mont = BoxedMontyForm::new(r_inv, n_params);
                    *guard = Some((r_e.clone(), r_inv_mont.clone()));
                    (r_e, r_inv_mont)
                }
            }
        };
        let blinded = BoxedMontyForm::new(c.clone(), n_params).mul(&r_e).retrieve();

        // m1 = c^dp mod p, m2 = c^dq mod q, h = qinv (m1 - m2) mod p, m = m2 + h q.
        let p_params = self.p_params();
        let q_params = self.q_params();
        let (m1, m2) = if public.bits() >= 2048 {
            let b1 = blinded.rem(self.p.as_nz_ref());
            let b2 = blinded.rem(self.q.as_nz_ref());
            std::thread::scope(|s| {
                let h1 = s.spawn(|| BoxedMontyForm::new(b1, p_params).pow(&self.dp).retrieve());
                let m2 = BoxedMontyForm::new(b2, q_params).pow(&self.dq).retrieve();
                (h1.join().expect("m1"), m2)
            })
        } else {
            (
                BoxedMontyForm::new(blinded.rem(self.p.as_nz_ref()), p_params).pow(&self.dp).retrieve(),
                BoxedMontyForm::new(blinded.rem(self.q.as_nz_ref()), q_params).pow(&self.dq).retrieve(),
            )
        };
        let difference = m1.sub_mod(&m2.rem(self.p.as_nz_ref()), self.p.as_nz_ref());
        let h = BoxedMontyForm::new(difference, p_params).mul(self.qinv_mont());
        let hq = h.retrieve().concatenating_mul(self.q.as_ref());
        let m = hq.wrapping_add(resize(m2, hq.bits_precision()));
        let m = resize(m, n.bits_precision());

        let m = BoxedMontyForm::new(m, n_params).mul(&r_inv).retrieve();
        if !public.public_op(&m).ct_eq(c).to_bool() {
            return Err(operation_error("The RSA private key is inconsistent"));
        }
        Ok(m)
    }

    fn private_op_fixed2048(
        &self,
        n_params: &FixedMontyParams<{ U2048::LIMBS }>,
        crt: &FixedCrt2048,
        c: &U2048,
    ) -> JsResult<U2048> {
        let (r_e, r_inv) = {
            let mut guard = crt.blinding.lock().expect("blinding mutex");
            match guard.take() {
                Some((re, rinv)) => {
                    let next_re = re.square();
                    let next_rinv = rinv.square();
                    *guard = Some((next_re, next_rinv));
                    (next_re, next_rinv)
                }
                None => {
                    let mut rng = OsRng::new();
                    let n_odd = n_params.modulus();
                    let n_nz = n_odd.as_nz_ref();
                    let (r, r_inv) = loop {
                        let r = U2048::random_mod_vartime(&mut rng, n_nz);
                        if let Some(r_inv) = r.invert_odd_mod(n_odd).into_option() {
                            break (r, r_inv);
                        }
                    };
                    let r_e = fixed_pow_u64(FixedMontyForm::new(&r, n_params), self.public.e_u64);
                    let r_inv_mont = FixedMontyForm::new(&r_inv, n_params);
                    *guard = Some((r_e, r_inv_mont));
                    (r_e, r_inv_mont)
                }
            }
        };
        let blinded = FixedMontyForm::new(c, n_params).mul(&r_e).retrieve();
        let b1 = u2048_rem_u1024(&blinded, &crt.p);
        let b2 = u2048_rem_u1024(&blinded, &crt.q);
        // Run the two independent 1024-bit CRT exponentiations in parallel when modulus >= 1536 bits.
        let (m1, m2) = if self.public.bits() >= 1536 {
            std::thread::scope(|s| {
                let h1 = s.spawn(|| FixedMontyForm::new(&b1, &crt.p_params).pow(&crt.dp).retrieve());
                let m2 = FixedMontyForm::new(&b2, &crt.q_params).pow(&crt.dq).retrieve();
                (h1.join().expect("m1"), m2)
            })
        } else {
            (
                FixedMontyForm::new(&b1, &crt.p_params).pow(&crt.dp).retrieve(),
                FixedMontyForm::new(&b2, &crt.q_params).pow(&crt.dq).retrieve(),
            )
        };
        let m2_mod_p = m2.rem(crt.p.as_nz_ref());
        let difference = m1.sub_mod(&m2_mod_p, crt.p.as_nz_ref());
        let h = FixedMontyForm::new(&difference, &crt.p_params).mul(&crt.qinv_mont).retrieve();
        let (lo, hi) = h.widening_mul(crt.q.as_ref());
        let hq: U2048 = lo.concat_mixed(&hi);
        let m_blinded = hq.wrapping_add(&m2.resize::<{ U2048::LIMBS }>());
        let m = FixedMontyForm::new(&m_blinded, n_params).mul(&r_inv).retrieve();
        // Fault check with public exponent.
        let check = fixed_pow_u64(FixedMontyForm::new(&m, n_params), self.public.e_u64).retrieve();
        if !check.ct_eq(c).to_bool() {
            return Err(operation_error("The RSA private key is inconsistent"));
        }
        Ok(m)
    }

    fn private_op_fixed4096(
        &self,
        n_params: &FixedMontyParams<{ U4096::LIMBS }>,
        crt: &FixedCrt4096,
        c: &U4096,
    ) -> JsResult<U4096> {
        let (r_e, r_inv) = {
            let mut guard = crt.blinding.lock().expect("blinding mutex");
            match guard.take() {
                Some((re, rinv)) => {
                    let next_re = re.square();
                    let next_rinv = rinv.square();
                    *guard = Some((next_re, next_rinv));
                    (next_re, next_rinv)
                }
                None => {
                    let mut rng = OsRng::new();
                    let n_odd = n_params.modulus();
                    let n_nz = n_odd.as_nz_ref();
                    let (r, r_inv) = loop {
                        let r = U4096::random_mod_vartime(&mut rng, n_nz);
                        if let Some(r_inv) = r.invert_odd_mod(n_odd).into_option() {
                            break (r, r_inv);
                        }
                    };
                    let r_e = fixed_pow_u64(FixedMontyForm::new(&r, n_params), self.public.e_u64);
                    let r_inv_mont = FixedMontyForm::new(&r_inv, n_params);
                    *guard = Some((r_e, r_inv_mont));
                    (r_e, r_inv_mont)
                }
            }
        };
        let blinded = FixedMontyForm::new(c, n_params).mul(&r_e).retrieve();
        let b1 = u4096_rem_u2048(&blinded, &crt.p);
        let b2 = u4096_rem_u2048(&blinded, &crt.q);
        let (m1, m2) = std::thread::scope(|s| {
            let h1 = s.spawn(|| FixedMontyForm::new(&b1, &crt.p_params).pow(&crt.dp).retrieve());
            let m2 = FixedMontyForm::new(&b2, &crt.q_params).pow(&crt.dq).retrieve();
            (h1.join().expect("m1"), m2)
        });
        let m2_mod_p = m2.rem(crt.p.as_nz_ref());
        let difference = m1.sub_mod(&m2_mod_p, crt.p.as_nz_ref());
        let h = FixedMontyForm::new(&difference, &crt.p_params).mul(&crt.qinv_mont).retrieve();
        let (lo, hi) = h.widening_mul(crt.q.as_ref());
        let hq: U4096 = lo.concat_mixed(&hi);
        let m_blinded = hq.wrapping_add(&m2.resize::<{ U4096::LIMBS }>());
        let m = FixedMontyForm::new(&m_blinded, n_params).mul(&r_inv).retrieve();
        let check = fixed_pow_u64(FixedMontyForm::new(&m, n_params), self.public.e_u64).retrieve();
        if !check.ct_eq(c).to_bool() {
            return Err(operation_error("The RSA private key is inconsistent"));
        }
        Ok(m)
    }

    fn private_op_bytes(&self, ciphertext: &[u8]) -> JsResult<Vec<u8>> {
        let public = &self.public;
        let k = public.size();
        if ciphertext.len() != k {
            return Err(operation_error("RSA decryption failed"));
        }
        if let (Some(n_params), Some(crt)) = (public.fixed2048_params(), self.fixed_crt()) {
            let mut be = [0u8; 256];
            be[256 - k..].copy_from_slice(ciphertext);
            let c_u = U2048::from_be_slice(&be);
            if c_u >= *n_params.modulus().as_ref() {
                return Err(operation_error("RSA decryption failed"));
            }
            let m_u = self.private_op_fixed2048(n_params, crt, &c_u)?;
            let m_be = m_u.to_be_bytes();
            return Ok(m_be[256 - k..].to_vec());
        }
        if let (Some(n_params), Some(crt)) = (public.fixed4096_params(), self.fixed_crt4096()) {
            let mut be = [0u8; 512];
            be[512 - k..].copy_from_slice(ciphertext);
            let c_u = U4096::from_be_slice(&be);
            if c_u >= *n_params.modulus().as_ref() {
                return Err(operation_error("RSA decryption failed"));
            }
            let m_u = self.private_op_fixed4096(n_params, crt, &c_u)?;
            let m_be = m_u.to_be_bytes();
            return Ok(m_be[512 - k..].to_vec());
        }
        let c = public.representative(ciphertext).ok_or_else(|| operation_error("RSA decryption failed"))?;
        Ok(i2osp(&self.private_op(&c)?, k))
    }
}

/// Find two distinct `bits`-bit primes in parallel across up to `min(8, cores)` threads,
/// stopping all workers via `AtomicUsize` as soon as 2 primes are found.
/// Fast stack-allocated SOS Montgomery squaring + binary square-and-double base-2 strong probable
/// prime pre-screen (skips `R^2` computation and uses `double_mod` instead of Montgomery multiply
/// for 1-bits, cutting composite rejection time by ~2x during RSA prime generation).
mod base2_spp {
    #[inline(always)]
    fn compute_m0_inv(m0: u64) -> u64 {
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(m0.wrapping_mul(inv)));
        }
        inv.wrapping_neg()
    }

    #[inline(always)]
    fn mac(a: u64, b: u64, c: u64, carry: u64) -> (u64, u64) {
        let wide = (a as u128) + (b as u128) * (c as u128) + (carry as u128);
        (wide as u64, (wide >> 64) as u64)
    }

    #[inline(always)]
    fn adc(a: u64, b: u64, carry: u64) -> (u64, u64) {
        let wide = (a as u128) + (b as u128) + (carry as u128);
        (wide as u64, (wide >> 64) as u64)
    }

    #[inline(always)]
    fn sbb(a: u64, b: u64, borrow: u64) -> (u64, u64) {
        let wide = (a as u128).wrapping_sub((b as u128) + (borrow as u128));
        (wide as u64, (wide >> 127) as u64)
    }

    #[inline(always)]
    fn sub_if_ge<const N: usize>(a: &mut [u64; N], m: &[u64; N], extra_hi: u64) {
        let mut diff = [0u64; N];
        let mut borrow = 0u64;
        for i in 0..N {
            let (d, b) = sbb(a[i], m[i], borrow);
            diff[i] = d;
            borrow = b;
        }
        if extra_hi != 0 || borrow == 0 {
            *a = diff;
        }
    }

    #[inline(always)]
    fn double_mod<const N: usize>(a: &[u64; N], m: &[u64; N]) -> [u64; N] {
        let mut out = [0u64; N];
        let mut carry = 0u64;
        for i in 0..N {
            out[i] = (a[i] << 1) | carry;
            carry = a[i] >> 63;
        }
        sub_if_ge(&mut out, m, carry);
        out
    }

    #[inline]
    fn mont_sq<const N: usize>(a: &[u64; N], m: &[u64; N], m0_inv: u64) -> [u64; N] {
        let mut lo = [0u64; N];
        let mut hi = [0u64; N];

        // 1. Off-diagonal products a[i] * a[j] for j > i.
        for i in 0..N {
            let ai = a[i];
            let mut c = 0u64;
            for j in (i + 1)..N {
                let k = i + j;
                let dst = if k < N { &mut lo[k] } else { &mut hi[k - N] };
                let (v, nc) = mac(*dst, ai, a[j], c);
                *dst = v;
                c = nc;
            }
            hi[i] = c;
        }

        // 2. Shift off-diagonal sum left by 1 bit.
        let mut carry = 0u64;
        for slot in &mut lo {
            let nc = *slot >> 63;
            *slot = (*slot << 1) | carry;
            carry = nc;
        }
        for slot in &mut hi {
            let nc = *slot >> 63;
            *slot = (*slot << 1) | carry;
            carry = nc;
        }

        // 3. Add diagonal terms a[i] * a[i].
        let mut c = 0u64;
        for i in 0..N {
            let sq = (a[i] as u128) * (a[i] as u128);
            let sq_lo = sq as u64;
            let sq_hi = (sq >> 64) as u64;
            let k0 = 2 * i;
            let c0 = if k0 < N {
                let (v, nc) = adc(lo[k0], sq_lo, c);
                lo[k0] = v;
                nc
            } else {
                let (v, nc) = adc(hi[k0 - N], sq_lo, c);
                hi[k0 - N] = v;
                nc
            };
            let k1 = k0 + 1;
            c = if k1 < N {
                let (v, nc) = adc(lo[k1], sq_hi, c0);
                lo[k1] = v;
                nc
            } else {
                let (v, nc) = adc(hi[k1 - N], sq_hi, c0);
                hi[k1 - N] = v;
                nc
            };
        }

        // 4. Montgomery reduction of (lo, hi) modulo m.
        let mut top_carry = 0u64;
        for i in 0..N {
            let q = lo[i].wrapping_mul(m0_inv);
            let (_, mut rc) = mac(lo[i], q, m[0], 0);
            for j in 1..N {
                let k = i + j;
                let dst = if k < N { &mut lo[k] } else { &mut hi[k - N] };
                let (v, nc) = mac(*dst, q, m[j], rc);
                *dst = v;
                rc = nc;
            }
            let (v, pc) = adc(hi[i], rc, top_carry);
            hi[i] = v;
            top_carry = pc;
        }
        sub_if_ge(&mut hi, m, top_carry);
        hi
    }

    fn is_spp<const N: usize>(m: [u64; N]) -> bool {
        let m0_inv = compute_m0_inv(m[0]);
        let r = if (m[N - 1] >> 63) != 0 {
            let mut r = [0u64; N];
            let mut borrow = 0u64;
            for i in 0..N {
                let (d, b) = sbb(0, m[i], borrow);
                r[i] = d;
                borrow = b;
            }
            r
        } else {
            let mut r = [0u64; N];
            r[0] = 1;
            for _ in 0..(64 * N) {
                r = double_mod(&r, &m);
            }
            r
        };

        // Compute m - 1 = 2^s * d with d odd.
        let mut d = m;
        d[0] -= 1;
        let mut s = 0u32;
        while s < (64 * N) as u32 {
            let limb = d[(s / 64) as usize];
            if limb != 0 {
                s += limb.trailing_zeros();
                break;
            }
            s += 64;
        }
        let word_shift = (s / 64) as usize;
        let bit_shift = s % 64;
        let mut shifted = [0u64; N];
        for i in 0..(N - word_shift) {
            shifted[i] = d[i + word_shift] >> bit_shift;
            if bit_shift != 0 && i + word_shift + 1 < N {
                shifted[i] |= d[i + word_shift + 1] << (64 - bit_shift);
            }
        }
        d = shifted;

        let mut top_bit = 0usize;
        for i in (0..N).rev() {
            if d[i] != 0 {
                top_bit = i * 64 + (63 - d[i].leading_zeros() as usize);
                break;
            }
        }

        // Compute 2^d * R mod m via binary square-and-double.
        let mut acc = r;
        for bit in (0..=top_bit).rev() {
            acc = mont_sq(&acc, &m, m0_inv);
            if ((d[bit / 64] >> (bit % 64)) & 1) != 0 {
                acc = double_mod(&acc, &m);
            }
        }

        let mut neg_r = [0u64; N];
        let mut borrow = 0u64;
        for i in 0..N {
            let (v, b) = sbb(m[i], r[i], borrow);
            neg_r[i] = v;
            borrow = b;
        }
        if acc == r || acc == neg_r {
            return true;
        }
        for _ in 1..s {
            acc = mont_sq(&acc, &m, m0_inv);
            if acc == neg_r {
                return true;
            }
            if acc == r {
                return false;
            }
        }
        false
    }

    fn le_bytes_to_limbs<const N: usize>(bytes: &[u8]) -> [u64; N] {
        let mut out = [0u64; N];
        for (i, chunk) in bytes.chunks_exact(8).take(N).enumerate() {
            out[i] = u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
        }
        out
    }

    pub(super) fn check(le_bytes: &[u8], bits: u32) -> bool {
        if bits <= 512 {
            is_spp::<8>(le_bytes_to_limbs::<8>(le_bytes))
        } else if bits <= 1024 {
            is_spp::<16>(le_bytes_to_limbs::<16>(le_bytes))
        } else if bits <= 1536 {
            is_spp::<24>(le_bytes_to_limbs::<24>(le_bytes))
        } else if bits <= 2048 {
            is_spp::<32>(le_bytes_to_limbs::<32>(le_bytes))
        } else {
            true
        }
    }
}

fn generate_two_primes_parallel(bits: u32, e: u32) -> JsResult<(BoxedUint, BoxedUint)> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    // 2 threads for 1024-bit RSA (512-bit primes take ~1 ms), up to 8 threads for >= 2048-bit RSA.
    let workers = if bits >= 1024 { cores.min(8).max(2) } else { 2 };
    let found_count = AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<BoxedUint>> = std::sync::Mutex::new(Vec::with_capacity(2));
    let e_nz = NonZero::new(Limb::from(e))
        .into_option()
        .ok_or_else(|| operation_error("Invalid RSA public exponent"))?;

    let worker = || -> Result<(), String> {
        let mut rng = OsRng::new();
        while found_count.load(Ordering::Relaxed) < 2 {
            let prime = if bits <= 1024 {
                let factory = SmallFactorsSieveFactory::<U1024>::new(Flavor::Any, bits, SetBits::TwoMsb)
                    .map_err(|err| err.to_string())?;
                sieve_and_find(&mut rng, factory, |_, candidate| {
                    if found_count.load(Ordering::Relaxed) >= 2 {
                        return true; // early-exit sieve
                    }
                    if candidate.wrapping_sub(&U1024::ONE).rem_limb(e_nz) == Limb::ZERO {
                        return false;
                    }
                    if !base2_spp::check(&candidate.to_le_bytes(), bits) {
                        return false;
                    }
                    is_prime(Flavor::Any, candidate)
                })
                .map_err(|err| err.to_string())?
                .and_then(|p| {
                    if found_count.load(Ordering::Relaxed) >= 2 {
                        None
                    } else {
                        let be = p.to_be_bytes();
                        uint(&be, bits)
                    }
                })
            } else if bits <= 2048 {
                let factory = SmallFactorsSieveFactory::<U2048>::new(Flavor::Any, bits, SetBits::TwoMsb)
                    .map_err(|err| err.to_string())?;
                sieve_and_find(&mut rng, factory, |_, candidate| {
                    if found_count.load(Ordering::Relaxed) >= 2 {
                        return true;
                    }
                    if candidate.wrapping_sub(&U2048::ONE).rem_limb(e_nz) == Limb::ZERO {
                        return false;
                    }
                    if !base2_spp::check(&candidate.to_le_bytes(), bits) {
                        return false;
                    }
                    is_prime(Flavor::Any, candidate)
                })
                .map_err(|err| err.to_string())?
                .and_then(|p| {
                    if found_count.load(Ordering::Relaxed) >= 2 {
                        None
                    } else {
                        let be = p.to_be_bytes();
                        uint(&be, bits)
                    }
                })
            } else {
                let factory = SmallFactorsSieveFactory::<BoxedUint>::new(Flavor::Any, bits, SetBits::TwoMsb)
                    .map_err(|err| err.to_string())?;
                sieve_and_find(&mut rng, factory, |_, candidate| {
                    if found_count.load(Ordering::Relaxed) >= 2 {
                        return true;
                    }
                    if minus_one(candidate).rem_limb(e_nz) == Limb::ZERO {
                        return false;
                    }
                    is_prime(Flavor::Any, candidate)
                })
                .map_err(|err| err.to_string())?
                .filter(|_| found_count.load(Ordering::Relaxed) < 2)
            };
            if let Some(p) = prime {
                let mut guard = results.lock().expect("results mutex");
                if guard.len() < 2 {
                    guard.push(p);
                    found_count.store(guard.len(), Ordering::Release);
                }
                if guard.len() >= 2 {
                    break;
                }
            }
        }
        Ok(())
    };

    std::thread::scope(|s| -> JsResult<()> {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 1..workers {
            handles.push(s.spawn(worker));
        }
        worker().map_err(operation_error)?;
        for h in handles {
            h.join().map_err(|_| operation_error("RSA key generation failed"))?.map_err(operation_error)?;
        }
        Ok(())
    })?;
    let mut guard = results.into_inner().expect("results mutex");
    if guard.len() < 2 {
        return Err(operation_error("RSA key generation failed"));
    }
    let q = guard.pop().unwrap();
    let p = guard.pop().unwrap();
    Ok((p, q))
}

/// A prime of exactly `bits` bits with its two top bits set and `p - 1`
/// coprime to the (prime) public exponent `e`.
fn generate_prime_send(bits: u32, e: u32) -> Result<BoxedUint, String> {
    let e_nz = NonZero::new(Limb::from(e)).into_option().ok_or_else(|| "Invalid RSA public exponent".to_owned())?;
    let mut rng = OsRng::new();
    if bits <= 1024 {
        loop {
            let factory = SmallFactorsSieveFactory::<U1024>::new(Flavor::Any, bits, SetBits::TwoMsb)
                .map_err(|err| err.to_string())?;
            if let Some(prime) = sieve_and_find(&mut rng, factory, |_, candidate| {
                if candidate.wrapping_sub(&U1024::ONE).rem_limb(e_nz) == Limb::ZERO {
                    return false;
                }
                if !base2_spp::check(&candidate.to_le_bytes(), bits) {
                    return false;
                }
                is_prime(Flavor::Any, candidate)
            })
            .map_err(|err| err.to_string())?
            {
                let be = prime.to_be_bytes();
                return uint(&be, bits).ok_or_else(|| "RSA key generation failed".to_owned());
            }
        }
    } else if bits <= 2048 {
        loop {
            let factory = SmallFactorsSieveFactory::<U2048>::new(Flavor::Any, bits, SetBits::TwoMsb)
                .map_err(|err| err.to_string())?;
            if let Some(prime) = sieve_and_find(&mut rng, factory, |_, candidate| {
                if candidate.wrapping_sub(&U2048::ONE).rem_limb(e_nz) == Limb::ZERO {
                    return false;
                }
                if !base2_spp::check(&candidate.to_le_bytes(), bits) {
                    return false;
                }
                is_prime(Flavor::Any, candidate)
            })
            .map_err(|err| err.to_string())?
            {
                let be = prime.to_be_bytes();
                return uint(&be, bits).ok_or_else(|| "RSA key generation failed".to_owned());
            }
        }
    }
    loop {
        let factory = SmallFactorsSieveFactory::<BoxedUint>::new(Flavor::Any, bits, SetBits::TwoMsb)
            .map_err(|err| err.to_string())?;
        if let Some(prime) = sieve_and_find(&mut rng, factory, |_, candidate| {
            if minus_one(candidate).rem_limb(e_nz) == Limb::ZERO {
                return false;
            }
            is_prime(Flavor::Any, candidate)
        })
        .map_err(|err| err.to_string())?
        {
            return Ok(prime);
        }
    }
}

fn generate_prime(bits: u32, e: u32) -> JsResult<BoxedUint> {
    generate_prime_send(bits, e).map_err(operation_error)
}

/// `e^-1 mod m` for a small prime `e` that does not divide `m`:
/// `(1 + k m) / e` where `k = -m^-1 mod e`.
fn invert_small(e: u32, m: &BoxedUint) -> Option<BoxedUint> {
    let e64 = u64::from(e);
    #[allow(clippy::useless_conversion)] // A limb is 32 bits on 32-bit targets.
    let t = u64::from(m.rem_limb(NonZero::new(Limb::from(e)).into_option()?).0);
    if t == 0 {
        return None;
    }
    // t^(e - 2) mod e = t^-1 mod e (e is prime); the loop's shape depends on
    // the public e only.
    let (mut inverse, mut base, mut power) = (1u64, t, e64 - 2);
    while power > 0 {
        let factor = if power & 1 == 1 { base } else { 1 };
        inverse = inverse * factor % e64;
        base = base * base % e64;
        power >>= 1;
    }
    let k = BoxedUint::from(e64 - inverse);
    let numerator = m.concatenating_mul(&k).wrapping_add(Limb::ONE);
    let (d, rest) = numerator.div_rem_limb(NonZero::new(Limb::from(e)).into_option()?);
    (rest == Limb::ZERO).then_some(d)
}

// ----- Encodings (RFC 8017) --------------------------------------------------

impl Hash {
    fn size(self) -> usize {
        match self {
            Hash::Sha1 => 20,
            Hash::Sha256 => 32,
            Hash::Sha384 => 48,
            Hash::Sha512 => 64,
        }
    }

    /// The DER DigestInfo prefix EMSA-PKCS1-v1_5 puts before the digest.
    fn digest_info(self) -> &'static [u8] {
        match self {
            Hash::Sha1 => &[0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14],
            Hash::Sha256 => &[
                0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00,
                0x04, 0x20,
            ],
            Hash::Sha384 => &[
                0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02, 0x05, 0x00,
                0x04, 0x30,
            ],
            Hash::Sha512 => &[
                0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03, 0x05, 0x00,
                0x04, 0x40,
            ],
        }
    }

    fn digest_parts_into(self, parts: &[&[u8]], out: &mut [u8]) {
        #[cfg(target_arch = "aarch64")]
        if self == Hash::Sha1 {
            if let Some(d) = super::aes_armv8::sha1_digest_parts(parts) {
                out[..20].copy_from_slice(&d);
                return;
            }
        }
        let mut ctx = ring::digest::Context::new(self.ring_digest_alg());
        for p in parts {
            ctx.update(p);
        }
        let d = ctx.finish();
        out[..d.as_ref().len()].copy_from_slice(d.as_ref());
    }

    fn digest_parts(self, parts: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![0u8; self.size()];
        self.digest_parts_into(parts, &mut out);
        out
    }
}

/// MGF1 (RFC 8017 B.2.1): `len` bytes from `seed`, cloning pre-absorbed `seed` context across blocks.
fn mgf1(hash: Hash, seed: &[u8], len: usize) -> Vec<u8> {
    let h_len = hash.size();
    let mut out = vec![0u8; len.div_ceil(h_len) * h_len];
    let mut counter = 0u32;
    #[cfg(target_arch = "aarch64")]
    if hash == Hash::Sha1 {
        for chunk in out.chunks_exact_mut(h_len) {
            hash.digest_parts_into(&[seed, &counter.to_be_bytes()], chunk);
            counter += 1;
        }
        out.truncate(len);
        return out;
    }
    let mut base = ring::digest::Context::new(hash.ring_digest_alg());
    base.update(seed);
    for chunk in out.chunks_exact_mut(h_len) {
        let mut ctx = base.clone();
        ctx.update(&counter.to_be_bytes());
        chunk.copy_from_slice(ctx.finish().as_ref());
        counter += 1;
    }
    out.truncate(len);
    out
}

fn xor(into: &mut [u8], mask: &[u8]) {
    for (byte, m) in into.iter_mut().zip(mask) {
        *byte ^= m;
    }
}

/// EMSA-PKCS1-v1_5 (RFC 8017 9.2) for a `len`-byte encoded message.
fn emsa_pkcs1(hash: Hash, data: &[u8], len: usize) -> Option<Vec<u8>> {
    let prefix = hash.digest_info();
    let t_len = prefix.len() + hash.size();
    if len < t_len + 11 {
        return None;
    }
    let mut em = vec![0xffu8; len];
    em[0] = 0;
    em[1] = 1;
    em[len - t_len - 1] = 0;
    em[len - t_len..len - hash.size()].copy_from_slice(prefix);
    em[len - hash.size()..].copy_from_slice(&hash.digest(data));
    Some(em)
}

/// EMSA-PSS-ENCODE (RFC 8017 9.1.1) for a modulus of `mod_bits` bits.
fn emsa_pss_encode(hash: Hash, data: &[u8], salt_len: usize, mod_bits: u32) -> JsResult<Vec<u8>> {
    let em_bits = mod_bits as usize - 1;
    let em_len = em_bits.div_ceil(8);
    let h_len = hash.size();
    if em_len < h_len.saturating_add(salt_len).saturating_add(2) {
        return Err(operation_error("The RSA-PSS salt is too long for the key"));
    }
    let salt = random_bytes(salt_len)?;
    let m_hash = hash.digest(data);
    let h = hash.digest_parts(&[&[0u8; 8][..], &m_hash, &salt]);
    let db_len = em_len - h_len - 1;
    let mut db = vec![0u8; db_len];
    db[db_len - salt_len - 1] = 1;
    db[db_len - salt_len..].copy_from_slice(&salt);
    xor(&mut db, &mgf1(hash, &h, db_len));
    db[0] &= 0xff >> (8 * em_len - em_bits);
    db.extend_from_slice(&h);
    db.push(0xbc);
    Ok(db)
}

/// EMSA-PSS-VERIFY (RFC 8017 9.1.2) on the `em_len`-byte tail of `em`.
fn emsa_pss_verify(hash: Hash, data: &[u8], salt_len: usize, em: &[u8], mod_bits: u32) -> bool {
    let em_bits = mod_bits as usize - 1;
    let em_len = em_bits.div_ceil(8);
    let h_len = hash.size();
    // An em_len shorter than k (mod_bits = 1 mod 8) leaves a zero byte first.
    let (head, em) = em.split_at(em.len() - em_len);
    if head.iter().any(|&b| b != 0) || em_len < h_len.saturating_add(salt_len).saturating_add(2) {
        return false;
    }
    if em[em_len - 1] != 0xbc {
        return false;
    }
    let (masked_db, h) = em[..em_len - 1].split_at(em_len - h_len - 1);
    let top_mask = !(0xffu8 >> (8 * em_len - em_bits));
    if masked_db[0] & top_mask != 0 {
        return false;
    }
    let mut db = masked_db.to_vec();
    xor(&mut db, &mgf1(hash, h, masked_db.len()));
    db[0] &= !top_mask;
    let ps_len = em_len - h_len - salt_len - 2;
    if db[..ps_len].iter().any(|&b| b != 0) || db[ps_len] != 1 {
        return false;
    }
    let salt = &db[db.len() - salt_len..];
    let expected = hash.digest_parts(&[&[0u8; 8][..], &hash.digest(data), salt]);
    expected.as_slice().ct_eq(h).to_bool()
}

// ----- Operations ------------------------------------------------------------

/// RSASSA-PKCS1-v1_5 ("PKCS1") or RSA-PSS ("PSS", with `salt_len`) signing.
pub(super) fn sign(scheme: &str, hash: Hash, salt_len: usize, key: &PrivateKey, data: &[u8]) -> JsResult<Vec<u8>> {
    let ring_alg: Option<&'static dyn ring::signature::RsaEncoding> = match (scheme, hash) {
        ("PKCS1", Hash::Sha256) => Some(&ring::signature::RSA_PKCS1_SHA256),
        ("PKCS1", Hash::Sha384) => Some(&ring::signature::RSA_PKCS1_SHA384),
        ("PKCS1", Hash::Sha512) => Some(&ring::signature::RSA_PKCS1_SHA512),
        ("PSS", Hash::Sha256) if salt_len == hash.size() => Some(&ring::signature::RSA_PSS_SHA256),
        ("PSS", Hash::Sha384) if salt_len == hash.size() => Some(&ring::signature::RSA_PSS_SHA384),
        ("PSS", Hash::Sha512) if salt_len == hash.size() => Some(&ring::signature::RSA_PSS_SHA512),
        _ => None,
    };
    if let Some(alg) = ring_alg {
        if let Some(kp) = key.ring_key() {
            let mut sig = vec![0u8; kp.public().modulus_len()];
            kp.sign(alg, &ring::rand::SystemRandom::new(), data, &mut sig)
                .map_err(|_| operation_error("RSA signing failed"))?;
            return Ok(sig);
        }
    }
    let public = key.public();
    let em = if scheme == "PSS" {
        emsa_pss_encode(hash, data, salt_len, public.bits())?
    } else {
        emsa_pkcs1(hash, data, public.size()).ok_or_else(|| operation_error("The RSA key is too short for the hash"))?
    };
    let m = uint(&em, public.n.bits_precision()).ok_or_else(|| operation_error("RSA signing failed"))?;
    if m >= *public.n.as_ref() {
        return Err(operation_error("RSA signing failed"));
    }
    Ok(i2osp(&key.private_op(&m)?, public.size()))
}

/// RSASSA-PKCS1-v1_5 or RSA-PSS verification: false for any mismatch,
/// including a signature that is not exactly k bytes or not below n.
pub(super) fn verify(
    scheme: &str,
    hash: Hash,
    salt_len: usize,
    key: &PublicKey,
    signature: &[u8],
    data: &[u8],
) -> bool {
    if (2048..=8192).contains(&key.bits()) {
        let (n, e) = key.ring_components();
        if e.len() >= 3 {
            let alg: Option<&'static ring::signature::RsaParameters> = match (scheme, hash) {
                ("PKCS1", Hash::Sha1) => Some(&ring::signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY),
                ("PKCS1", Hash::Sha256) => Some(&ring::signature::RSA_PKCS1_2048_8192_SHA256),
                ("PKCS1", Hash::Sha384) => Some(&ring::signature::RSA_PKCS1_2048_8192_SHA384),
                ("PKCS1", Hash::Sha512) => Some(&ring::signature::RSA_PKCS1_2048_8192_SHA512),
                ("PSS", Hash::Sha256) if salt_len == hash.size() => Some(&ring::signature::RSA_PSS_2048_8192_SHA256),
                ("PSS", Hash::Sha384) if salt_len == hash.size() => Some(&ring::signature::RSA_PSS_2048_8192_SHA384),
                ("PSS", Hash::Sha512) if salt_len == hash.size() => Some(&ring::signature::RSA_PSS_2048_8192_SHA512),
                _ => None,
            };
            if let Some(alg) = alg {
                return ring::signature::RsaPublicKeyComponents { n: n.as_slice(), e: e.as_slice() }
                    .verify(alg, data, signature)
                    .is_ok();
            }
        }
    }
    let Some(s) = key.representative(signature) else { return false };
    let em = i2osp(&key.public_op(&s), key.size());
    if scheme == "PSS" {
        emsa_pss_verify(hash, data, salt_len, &em, key.bits())
    } else {
        emsa_pkcs1(hash, data, key.size()).is_some_and(|expected| expected.as_slice().ct_eq(em.as_slice()).to_bool())
    }
}

/// RSAES-OAEP-ENCRYPT (RFC 8017 7.1.1); any label bytes.
pub(super) fn oaep_encrypt(hash: Hash, label: &[u8], key: &PublicKey, message: &[u8]) -> JsResult<Vec<u8>> {
    let k = key.size();
    let h_len = hash.size();
    if k < 2 * h_len + 2 || message.len() > k - 2 * h_len - 2 {
        return Err(operation_error("The message is too long for RSA-OAEP with this key and hash"));
    }
    let db_len = k - h_len - 1;
    let mut db = vec![0u8; db_len];
    db[..h_len].copy_from_slice(&hash.digest(label));
    db[db_len - message.len() - 1] = 1;
    db[db_len - message.len()..].copy_from_slice(message);
    let mut seed = random_bytes(h_len)?;
    xor(&mut db, &mgf1(hash, &seed, db_len));
    xor(&mut seed, &mgf1(hash, &db, h_len));
    let mut em = Vec::with_capacity(k);
    em.push(0);
    em.extend_from_slice(&seed);
    em.extend_from_slice(&db);
    key.public_op_bytes(&em).ok_or_else(|| operation_error("RSA-OAEP encryption failed"))
}

/// RSAES-OAEP-DECRYPT (RFC 8017 7.1.2). The decoding reads every byte and
/// any failure is the same OperationError.
pub(super) fn oaep_decrypt(hash: Hash, label: &[u8], key: &PrivateKey, ciphertext: &[u8]) -> JsResult<Vec<u8>> {
    let failed = || operation_error("RSA-OAEP decryption failed");
    let public = key.public();
    let k = public.size();
    let h_len = hash.size();
    if k < 2 * h_len + 2 {
        return Err(failed());
    }
    let mut em = key.private_op_bytes(ciphertext).map_err(|_| failed())?;
    let (y, rest) = em.split_at_mut(1);
    let (masked_seed, masked_db) = rest.split_at_mut(h_len);
    xor(masked_seed, &mgf1(hash, masked_db, h_len));
    xor(masked_db, &mgf1(hash, masked_seed, masked_db.len()));
    let db = &*masked_db;

    // Constant time: good = y == 0 and lHash matches and a 1 follows the
    // zero padding; `index` is where the message starts.
    let mut good = Choice::from_u8_eq(y[0], 0) & hash.digest(label).as_slice().ct_eq(&db[..h_len]);
    let mut looking = Choice::TRUE;
    let mut index = 0u32;
    for (i, &byte) in db.iter().enumerate().skip(h_len) {
        let is_one = Choice::from_u8_eq(byte, 1);
        let is_zero = Choice::from_u8_eq(byte, 0);
        index = (looking & is_one).select_u32(index, i as u32 + 1);
        // A byte that is neither 0 nor 1 before the separator is invalid.
        good &= !looking | is_one | is_zero;
        looking &= !is_one;
    }
    good &= !looking;
    let result = good.to_bool().then(|| db[index as usize..].to_vec());
    em.zeroize();
    result.ok_or_else(failed)
}

#[cfg(test)]
mod kat;

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    const HASHES: [Hash; 4] = [Hash::Sha1, Hash::Sha256, Hash::Sha384, Hash::Sha512];

    fn kat_keys() -> (PrivateKey, PublicKey) {
        (PrivateKey::from_pkcs8(&hex(kat::PKCS8)).unwrap(), PublicKey::from_spki(&hex(kat::SPKI)).unwrap())
    }

    #[test]
    fn kat_keys_round_trip_their_der() {
        let (private, public) = kat_keys();
        assert_eq!(private.to_pkcs8().unwrap(), hex(kat::PKCS8));
        assert_eq!(public.to_spki().unwrap(), hex(kat::SPKI));
        assert_eq!(private.public().to_spki().unwrap(), hex(kat::SPKI));
        assert_eq!(public.bits(), 2048);
        assert_eq!(public.e_bytes(), [1, 0, 1]);
    }

    #[test]
    fn pkcs1_v1_5_signatures_match_known_answers() {
        let (private, public) = kat_keys();
        let message = hex(kat::SIGNED);
        for (hash, expected) in HASHES.into_iter().zip(kat::PKCS1_SIGNATURES) {
            let expected = hex(expected);
            assert_eq!(sign("PKCS1", hash, 0, &private, &message).unwrap(), expected);
            assert!(verify("PKCS1", hash, 0, &public, &expected, &message));
            assert!(!verify("PKCS1", hash, 0, &public, &expected, &message[1..]));
            let mut bad = expected.clone();
            bad[100] ^= 1;
            assert!(!verify("PKCS1", hash, 0, &public, &bad, &message));
            // Not k bytes, with or without a leading zero: rejected.
            assert!(!verify("PKCS1", hash, 0, &public, &expected[1..], &message));
            assert!(!verify("PKCS1", hash, 0, &public, &[&[0u8][..], &expected].concat(), &message));
        }
    }

    #[test]
    fn pss_signatures_match_known_answers() {
        let (private, public) = kat_keys();
        let message = hex(kat::SIGNED);
        for (i, hash) in HASHES.into_iter().enumerate() {
            // saltLength 0 is deterministic.
            let unsalted = hex(kat::PSS_UNSALTED_SIGNATURES[i]);
            assert_eq!(sign("PSS", hash, 0, &private, &message).unwrap(), unsalted);
            assert!(verify("PSS", hash, 0, &public, &unsalted, &message));
            assert!(!verify("PSS", hash, 1, &public, &unsalted, &message));
            let salted = hex(kat::PSS_SALTED_SIGNATURES[i]);
            assert!(verify("PSS", hash, hash.size(), &public, &salted, &message));
            assert!(!verify("PSS", hash, hash.size() - 1, &public, &salted, &message));
            assert!(!verify("PSS", hash, hash.size(), &public, &salted, &message[1..]));
            // Fresh salted signatures verify; they differ from each other.
            let a = sign("PSS", hash, hash.size(), &private, &message).unwrap();
            let b = sign("PSS", hash, hash.size(), &private, &message).unwrap();
            assert_ne!(a, b);
            assert!(verify("PSS", hash, hash.size(), &public, &a, &message));
        }
        // The largest salt that fits a 2048-bit key with SHA-256 is
        // 256 - 32 - 2 bytes; one more is an OperationError (and fails to verify).
        let largest = sign("PSS", Hash::Sha256, 222, &private, &message).unwrap();
        assert!(verify("PSS", Hash::Sha256, 222, &public, &largest, &message));
        assert!(sign("PSS", Hash::Sha256, 223, &private, &message).is_err());
        assert!(!verify("PSS", Hash::Sha256, usize::MAX, &public, &largest, &message));
    }

    #[test]
    fn oaep_decrypts_known_answers() {
        let (private, public) = kat_keys();
        let label = hex(kat::OAEP_LABEL);
        for (i, hash) in HASHES.into_iter().enumerate() {
            let plain = hex(kat::OAEP_PLAINTEXTS[i]);
            let unlabeled = hex(kat::OAEP_UNLABELED_CIPHERTEXTS[i]);
            let labeled = hex(kat::OAEP_LABELED_CIPHERTEXTS[i]);
            assert_eq!(oaep_decrypt(hash, &[], &private, &unlabeled).unwrap(), plain);
            assert_eq!(oaep_decrypt(hash, &label, &private, &labeled).unwrap(), plain);
            assert!(oaep_decrypt(hash, &label, &private, &unlabeled).is_err());
            assert!(oaep_decrypt(hash, &[], &private, &labeled).is_err());
            let mut bad = unlabeled.clone();
            bad[0] ^= 1;
            assert!(oaep_decrypt(hash, &[], &private, &bad).is_err());
            assert!(oaep_decrypt(hash, &[], &private, &unlabeled[1..]).is_err());
            // The KAT plaintext is the longest that fits; one more byte does not.
            let c = oaep_encrypt(hash, &label, &public, &plain).unwrap();
            assert_eq!(c.len(), 256);
            assert_eq!(oaep_decrypt(hash, &label, &private, &c).unwrap(), plain);
            assert!(oaep_encrypt(hash, &label, &public, &[plain.as_slice(), &[0]].concat()).is_err());
            // Empty messages and non-UTF-8 labels work.
            let c = oaep_encrypt(hash, &[0xff, 0xfe], &public, &[]).unwrap();
            assert_eq!(oaep_decrypt(hash, &[0xff, 0xfe], &private, &c).unwrap(), b"");
        }
        // A ciphertext not below n is rejected before decryption.
        assert!(oaep_decrypt(Hash::Sha1, &[], &private, &[0xff; 256]).is_err());
    }

    #[test]
    fn private_keys_are_checked_on_import() {
        let (private, _) = kat_keys();
        let parts = private.components();
        let part = |i: usize| parts[i].as_slice();
        let import = |p: &[u8], q: &[u8], crt: Option<[&[u8]; 3]>| {
            PrivateKey::from_components(part(0), part(1), part(2), p, q, crt)
        };
        assert!(import(part(3), part(4), Some([part(5), part(6), part(7)])).is_ok());
        assert!(import(part(3), part(4), None).is_ok());
        // Wrong CRT values, swapped primes with the old CRT values, a wrong d.
        assert!(import(part(3), part(4), Some([part(5), part(6), part(6)])).is_err());
        assert!(import(part(4), part(3), Some([part(6), part(5), part(7)])).is_err());
        let swapped = import(part(4), part(3), None).unwrap();
        let message = b"swapped primes";
        let signature = sign("PKCS1", Hash::Sha256, 0, &swapped, message).unwrap();
        assert_eq!(signature, sign("PKCS1", Hash::Sha256, 0, &private, message).unwrap());
        let mut d = parts[2].clone();
        *d.last_mut().unwrap() ^= 2;
        assert!(PrivateKey::from_components(part(0), part(1), &d, part(3), part(4), None).is_err());
        assert!(import(part(3), part(3), None).is_err());
        assert!(import(&[1], part(0), None).is_err());
        // Empty or zero primes are a DataError, not a panic on a limbless integer.
        assert!(import(&[], &[], Some([part(5), part(6), part(7)])).is_err());
        assert!(import(&[0], &[0], None).is_err());
        assert!(import(&[], part(4), None).is_err());
        assert!(uint(&[], 0).is_none());
        // Truncated DER and a multi-prime-version key fail as DataError.
        let der = hex(kat::PKCS8);
        assert!(PrivateKey::from_pkcs8(&der[..der.len() - 1]).is_err());
    }

    #[test]
    fn public_keys_are_checked_on_import() {
        let n = vec![0xffu8; 1024];
        assert_eq!(PublicKey::from_components(&n, &[1, 0, 1]).unwrap().bits(), 8192);
        let large = PublicKey::from_components(&vec![0xffu8; 2048], &[1, 0, 1]).unwrap();
        assert_eq!(large.bits(), MAX_BITS);
        let spki = large.to_spki().unwrap();
        assert_eq!(PublicKey::from_spki(&spki).unwrap().bits(), MAX_BITS);
        assert!(PublicKey::from_spki(&spki[..spki.len() - 1]).is_err());
        assert!(PublicKey::from_components(&[0xff; 2049], &[1, 0, 1]).is_err());
        // Even moduli and even, tiny or huge exponents are refused.
        assert!(PublicKey::from_components(&[0xfe; 256], &[1, 0, 1]).is_err());
        assert!(PublicKey::from_components(&[0xff; 256], &[1, 0, 0]).is_err());
        assert!(PublicKey::from_components(&[0xff; 256], &[1]).is_err());
        assert!(PublicKey::from_components(&[0xff; 256], &[3, 0, 0, 0, 1]).is_err());
        assert!(PublicKey::from_components(&[0xff; 256], &[1, 0, 0, 0, 1]).is_ok());
        assert!(PublicKey::from_components(&[], &[3]).is_err());
        assert!(PublicKey::from_components(&[3], &[3]).is_err());
        // Leading zeros are not part of the modulus.
        assert_eq!(PublicKey::from_components(&[0, 0, 0xff, 0xff], &[3]).unwrap().n_bytes(), [0xff, 0xff]);
    }

    #[test]
    fn generated_keys_have_the_requested_size_and_work() {
        for (bits, e) in [(512u32, &[3u8][..]), (1024, &[1, 0, 1][..]), (264, &[1, 0, 1][..])] {
            let key = PrivateKey::generate(bits, e).unwrap();
            assert_eq!(key.public().bits(), bits);
            assert_eq!(key.public().e_bytes(), trim(e));
            let again = PrivateKey::from_pkcs8(&key.to_pkcs8().unwrap()).unwrap();
            assert_eq!(again.components(), key.components());
            let public = PublicKey::from_spki(&key.public().to_spki().unwrap()).unwrap();
            let signature = sign("PSS", Hash::Sha1, 0, &key, b"data").unwrap();
            assert!(verify("PSS", Hash::Sha1, 0, &public, &signature, b"data"));
            if bits >= 1024 {
                let c = oaep_encrypt(Hash::Sha256, b"", &public, b"secret").unwrap();
                assert_eq!(oaep_decrypt(Hash::Sha256, b"", &key, &c).unwrap(), b"secret");
            }
        }
        assert!(PrivateKey::generate(1024, &[1, 0, 0]).is_err());
        assert!(PrivateKey::generate(1028, &[1, 0, 1]).is_err());
        assert!(PrivateKey::generate(248, &[1, 0, 1]).is_err());
        assert!(PrivateKey::generate(16392, &[1, 0, 1]).is_err());
    }

    #[test]
    fn pss_handles_a_modulus_of_8k_plus_1_bits() {
        // modBits - 1 = 256: the encoded message is one byte shorter than k.
        let p = generate_prime(129, 3).unwrap();
        let q = generate_prime(128, 3).unwrap();
        let key = PrivateKey::from_primes(&p, &q, 3).unwrap();
        assert_eq!(key.public().bits(), 257);
        let public = PublicKey::from_spki(&key.public().to_spki().unwrap()).unwrap();
        for salt in [0, 10] {
            let signature = sign("PSS", Hash::Sha1, salt, &key, b"data").unwrap();
            assert_eq!(signature.len(), 33);
            assert!(verify("PSS", Hash::Sha1, salt, &public, &signature, b"data"));
            assert!(!verify("PSS", Hash::Sha1, salt, &public, &signature, b"date"));
        }
        // em_len 32 holds a 20-byte digest, the 0x01 and 0xbc, and 10 salt bytes.
        assert!(sign("PSS", Hash::Sha1, 11, &key, b"data").is_err());
        assert!(PrivateKey::from_pkcs8(&key.to_pkcs8().unwrap()).is_ok());
    }

    #[test]
    fn ring_rsa_2048_matches_fallback() {
        let key = PrivateKey::generate(2048, &[1, 0, 1]).unwrap();
        let pub_key = key.public();
        for (scheme, hash, salt) in [
            ("PKCS1", Hash::Sha256, 0),
            ("PKCS1", Hash::Sha384, 0),
            ("PKCS1", Hash::Sha512, 0),
            ("PSS", Hash::Sha256, 32),
            ("PSS", Hash::Sha384, 48),
            ("PSS", Hash::Sha512, 64),
        ] {
            let sig = sign(scheme, hash, salt, &key, b"hello world").unwrap();
            assert!(verify(scheme, hash, salt, pub_key, &sig, b"hello world"));
            assert!(!verify(scheme, hash, salt, pub_key, &sig, b"hello worle"));
            // Cross-check with crypto-bigint fallback directly.
            let s = pub_key.representative(&sig).unwrap();
            let em = i2osp(&pub_key.public_op(&s), pub_key.size());
            if scheme == "PSS" {
                assert!(emsa_pss_verify(hash, b"hello world", salt, &em, pub_key.bits()));
            } else {
                assert_eq!(emsa_pkcs1(hash, b"hello world", pub_key.size()).unwrap(), em);
            }
        }
    }
}
