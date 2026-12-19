//! ML-DSA-44, ML-DSA-65 and ML-DSA-87 (FIPS 204) for Web Crypto, over `keccak.rs`'s SHAKE128 and
//! SHAKE256 sponge. Byte-in, byte-out like `mlkem.rs`: a private key's material is its 32-byte
//! seed `xi` (the form `raw-seed` exports and the only one `pkcs8` exports), a public key's
//! material is the encoded verification key `pk`.
//!
//! Formats follow the Web Crypto Modern Algorithms spec and RFC 9881: `spki` and `pkcs8` with the
//! 2.16.840.1.101.3.4.3.{17,18,19} OIDs, `raw-public`, `raw-seed`, and the AKP JWK.

use super::{data_error, keccak, operation_error};
use crypto_bigint::zeroize::Zeroizing;
use p256::pkcs8::der::Decode as _;
use p256::pkcs8::ObjectIdentifier;
use pyro_js::{JsError, JsResult};

const Q: i32 = 8_380_417; // 2^23 - 2^13 + 1
const Q_I64: i64 = Q as i64;
const N: usize = 256;
const D: u32 = 13;
const INV_N: i64 = 8_347_681; // 256^-1 mod Q

type Poly = [i32; N];

/// The three FIPS 204 parameter sets: names, OID arc, cryptographic parameters, and byte sizes.
struct Params {
    name: &'static str,
    arc: u8,
    k: usize,
    l: usize,
    tau: usize,
    c_tilde_len: usize,
    gamma1: i32,
    gamma1_bits: usize,
    gamma2: i32,
    eta: i32,
    eta_bits: usize,
    beta: i32,
    omega: usize,
    public: usize,
    expanded: usize,
    signature: usize,
}

const SETS: [Params; 3] = [
    Params {
        name: "ML-DSA-44",
        arc: 17,
        k: 4,
        l: 4,
        tau: 39,
        c_tilde_len: 32,
        gamma1: 1 << 17,
        gamma1_bits: 18,
        gamma2: (Q - 1) / 88,
        eta: 2,
        eta_bits: 3,
        beta: 78,
        omega: 80,
        public: 1312,
        expanded: 2560,
        signature: 2420,
    },
    Params {
        name: "ML-DSA-65",
        arc: 18,
        k: 6,
        l: 5,
        tau: 49,
        c_tilde_len: 48,
        gamma1: 1 << 19,
        gamma1_bits: 20,
        gamma2: (Q - 1) / 32,
        eta: 4,
        eta_bits: 4,
        beta: 196,
        omega: 55,
        public: 1952,
        expanded: 4032,
        signature: 3309,
    },
    Params {
        name: "ML-DSA-87",
        arc: 19,
        k: 8,
        l: 7,
        tau: 60,
        c_tilde_len: 64,
        gamma1: 1 << 19,
        gamma1_bits: 20,
        gamma2: (Q - 1) / 32,
        eta: 2,
        eta_bits: 3,
        beta: 120,
        omega: 75,
        public: 2592,
        expanded: 4896,
        signature: 4627,
    },
];

fn params(name: &str) -> JsResult<&'static Params> {
    SETS.iter()
        .find(|s| s.name == name)
        .ok_or_else(|| JsError::dom("NotSupportedError", format!("Unsupported algorithm '{name}'")))
}

// ----- Modular arithmetic & NTT (FIPS 204 Algorithms 41-42) ----------------

const fn pow_mod(mut base: u64, mut exp: u32) -> i32 {
    let mut acc = 1u64;
    while exp > 0 {
        if exp & 1 != 0 {
            acc = (acc * base) % (Q as u64);
        }
        base = (base * base) % (Q as u64);
        exp >>= 1;
    }
    acc as i32
}

const Q_INV: i32 = 58_728_449; // Q^-1 mod 2^32
const R2_MOD_Q: i32 = 2_365_951; // 2^64 mod Q

const fn compute_zetas_mont() -> [i32; N] {
    let mut out = [0i32; N];
    let mut i = 0usize;
    while i < N {
        let br = (i as u8).reverse_bits() as u32;
        let z = pow_mod(1753, br) as i64;
        out[i] = ((z << 32) % Q_I64) as i32;
        i += 1;
    }
    out
}

const ZETAS_MONT: [i32; N] = compute_zetas_mont();
const INV_N_MONT: i32 = ((INV_N << 32) % Q_I64) as i32;
#[cfg(target_arch = "aarch64")]
const fn compute_zetas_qinv() -> [i32; N] {
    let mut out = [0i32; N];
    let mut i = 0usize;
    while i < N {
        out[i] = ZETAS_MONT[i].wrapping_mul(Q_INV);
        i += 1;
    }
    out
}
#[cfg(target_arch = "aarch64")]
const fn compute_inv_zetas_qinv() -> [i32; N] {
    let mut out = [0i32; N];
    let mut i = 0usize;
    while i < N {
        out[i] = (Q - ZETAS_MONT[i]).wrapping_mul(Q_INV);
        i += 1;
    }
    out
}
#[cfg(target_arch = "aarch64")]
const ZETAS_QINV: [i32; N] = compute_zetas_qinv();
#[cfg(target_arch = "aarch64")]
const INV_ZETAS_QINV: [i32; N] = compute_inv_zetas_qinv();
#[cfg(target_arch = "aarch64")]
const INV_N_QINV: i32 = INV_N_MONT.wrapping_mul(Q_INV);

#[inline(always)]
fn mont_reduce(a: i64) -> i32 {
    let t = (a as i32).wrapping_mul(Q_INV);
    let r = ((a - (t as i64) * Q_I64) >> 32) as i32;
    if r < 0 { r + Q } else { r }
}

#[inline(always)]
fn add_mod(a: i32, b: i32) -> i32 {
    let s = a + b;
    if s >= Q { s - Q } else { s }
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[inline(always)]
fn sub_mod(a: i32, b: i32) -> i32 {
    let d = a - b;
    if d < 0 { d + Q } else { d }
}

#[inline(always)]
fn mul_mod_mont(a: i32, b_mont: i32) -> i32 {
    mont_reduce((a as i64) * (b_mont as i64))
}

#[inline(always)]
fn to_mont(a: i32) -> i32 {
    mul_mod_mont(a, R2_MOD_Q)
}

#[inline(always)]
fn reduce_q(a: i32) -> i32 {
    let mut v = a;
    if v < 0 {
        v += Q;
    }
    if v >= Q {
        v -= Q;
    }
    v
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{N, Q, Q_INV};
    use std::arch::aarch64::*;

    /// Lazy signed Montgomery reduction: given 64-bit `a` with `|a| < 2^31 * Q`,
    /// returns `r ≡ a * 2^-32 (mod Q)` with `|r| < Q` (no conditional `+Q` branch/mask!).
    #[inline(always)]
    unsafe fn mont_reduce_lazy_x4(lo: int64x2_t, hi: int64x2_t) -> int32x4_t {
        unsafe {
            let a_lo = vuzp1q_s32(vreinterpretq_s32_s64(lo), vreinterpretq_s32_s64(hi));
            let t = vmulq_s32(a_lo, vdupq_n_s32(Q_INV));
            let q_vec = vdupq_n_s32(Q);
            let tq_lo = vmull_s32(vget_low_s32(t), vget_low_s32(q_vec));
            let tq_hi = vmull_high_s32(t, q_vec);
            let diff_lo = vsubq_s64(lo, tq_lo);
            let diff_hi = vsubq_s64(hi, tq_hi);
            vuzp2q_s32(vreinterpretq_s32_s64(diff_lo), vreinterpretq_s32_s64(diff_hi))
        }
    }

    /// 4-instruction lazy signed Montgomery multiplication via Seiler's `SQDMULH + SHSUB` trick
    /// with precomputed `b_qinv = b_mont.wrapping_mul(Q_INV)`:
    /// returns `r ≡ a * b_mont * 2^-32 (mod Q)` with `|r| < Q` for any `a: i32` and `0 <= b_mont < Q`.
    #[inline(always)]
    unsafe fn mul_mont_lazy_x4_precomp(a: int32x4_t, b_mont: int32x4_t, b_qinv: int32x4_t) -> int32x4_t {
        unsafe {
            let q_vec = vdupq_n_s32(Q);
            let t = vmulq_s32(a, b_qinv);
            let hi_ab = vqdmulhq_s32(a, b_mont);
            let hi_tq = vqdmulhq_s32(t, q_vec);
            vhsubq_s32(hi_ab, hi_tq)
        }
    }

    #[inline(always)]
    unsafe fn mul_mod_mont_x4_precomp(a: int32x4_t, b_mont: int32x4_t, b_qinv: int32x4_t) -> int32x4_t {
        unsafe {
            let q_vec = vdupq_n_s32(Q);
            let r = mul_mont_lazy_x4_precomp(a, b_mont, b_qinv);
            let mask = vreinterpretq_s32_u32(vcltzq_s32(r));
            vaddq_s32(r, vandq_s32(mask, q_vec))
        }
    }

    #[inline(always)]
    unsafe fn mont_reduce_x4(lo: int64x2_t, hi: int64x2_t) -> int32x4_t {
        unsafe {
            let r = mont_reduce_lazy_x4(lo, hi);
            let q_vec = vdupq_n_s32(Q);
            let mask = vreinterpretq_s32_u32(vcltzq_s32(r));
            vaddq_s32(r, vandq_s32(mask, q_vec))
        }
    }

    #[inline(always)]
    unsafe fn mul_mod_mont_x4(a: int32x4_t, b_mont: int32x4_t) -> int32x4_t {
        unsafe {
            let b_qinv = vmulq_s32(b_mont, vdupq_n_s32(Q_INV));
            mul_mod_mont_x4_precomp(a, b_mont, b_qinv)
        }
    }

    /// Reduce any signed `a` with `|a| < 2^31 - 2^22` into `[0, Q)` via Barrett reduction + conditional +Q.
    #[inline(always)]
    unsafe fn caddq_barrett_x4(a: int32x4_t) -> int32x4_t {
        unsafe {
            let q_vec = vdupq_n_s32(Q);
            let t = vshrq_n_s32::<23>(vaddq_s32(a, vdupq_n_s32(1 << 22)));
            let r = vmlsq_s32(a, t, q_vec);
            let lt = vreinterpretq_s32_u32(vcltzq_s32(r));
            let r = vaddq_s32(r, vandq_s32(lt, q_vec));
            let ge = vreinterpretq_s32_u32(vcgeq_s32(r, q_vec));
            vsubq_s32(r, vandq_s32(ge, q_vec))
        }
    }

    /// Lazy signed forward NTT: zero modular reductions inside the 8 butterfly layers!
    /// Growth bound: inputs in `[-Q, Q]`, each layer adds `|t| < Q`, after 8 layers `|w| <= 9*Q < 7.6e7 << 2^31`.
    /// Canonicalized to `[0, Q)` in one final vectorized Barrett pass.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn ntt(f: &[i32; N]) -> [i32; N] {
        unsafe {
            let mut w = *f;
            let mut m = 0usize;
            let mut len = 128usize;
            while len >= 4 {
                let mut start = 0usize;
                while start < N {
                    m += 1;
                    let z_vec = vdupq_n_s32(super::ZETAS_MONT[m]);
                    let zq_vec = vdupq_n_s32(super::ZETAS_QINV[m]);
                    let mut j = start;
                    let end = start + len;
                    while j < end {
                        let wj = vld1q_s32(w.as_ptr().add(j));
                        let wjl = vld1q_s32(w.as_ptr().add(j + len));
                        let t = mul_mont_lazy_x4_precomp(wjl, z_vec, zq_vec);
                        vst1q_s32(w.as_mut_ptr().add(j + len), vsubq_s32(wj, t));
                        vst1q_s32(w.as_mut_ptr().add(j), vaddq_s32(wj, t));
                        j += 4;
                    }
                    start += 2 * len;
                }
                len >>= 1;
            }
            // len = 2
            {
                let mut start = 0usize;
                while start < N {
                    let z0 = super::ZETAS_MONT[m + 1];
                    let z1 = super::ZETAS_MONT[m + 2];
                    let zq0 = super::ZETAS_QINV[m + 1];
                    let zq1 = super::ZETAS_QINV[m + 2];
                    m += 2;
                    let z_arr = [z0, z0, z1, z1];
                    let zq_arr = [zq0, zq0, zq1, zq1];
                    let z_vec = vld1q_s32(z_arr.as_ptr());
                    let zq_vec = vld1q_s32(zq_arr.as_ptr());
                    let v0 = vld1q_s32(w.as_ptr().add(start));
                    let v1 = vld1q_s32(w.as_ptr().add(start + 4));
                    let a = vcombine_s32(vget_low_s32(v0), vget_low_s32(v1));
                    let b = vcombine_s32(vget_high_s32(v0), vget_high_s32(v1));
                    let t = mul_mont_lazy_x4_precomp(b, z_vec, zq_vec);
                    let hi = vaddq_s32(a, t);
                    let lo = vsubq_s32(a, t);
                    vst1q_s32(w.as_mut_ptr().add(start), vcombine_s32(vget_low_s32(hi), vget_low_s32(lo)));
                    vst1q_s32(w.as_mut_ptr().add(start + 4), vcombine_s32(vget_high_s32(hi), vget_high_s32(lo)));
                    start += 8;
                }
            }
            // len = 1 + fused final canonicalization into [0, Q)
            {
                let mut start = 0usize;
                while start < N {
                    let z_vec = vld1q_s32(super::ZETAS_MONT.as_ptr().add(m + 1));
                    let zq_vec = vld1q_s32(super::ZETAS_QINV.as_ptr().add(m + 1));
                    m += 4;
                    let v0 = vld1q_s32(w.as_ptr().add(start));
                    let v1 = vld1q_s32(w.as_ptr().add(start + 4));
                    let a = vuzp1q_s32(v0, v1);
                    let b = vuzp2q_s32(v0, v1);
                    let t = mul_mont_lazy_x4_precomp(b, z_vec, zq_vec);
                    let hi = caddq_barrett_x4(vaddq_s32(a, t));
                    let lo = caddq_barrett_x4(vsubq_s32(a, t));
                    vst1q_s32(w.as_mut_ptr().add(start), vzip1q_s32(hi, lo));
                    vst1q_s32(w.as_mut_ptr().add(start + 4), vzip2q_s32(hi, lo));
                    start += 8;
                }
            }
            w
        }
    }

    /// Lazy signed inverse NTT: zero modular reductions inside the 8 butterfly layers!
    /// Max bound before final `INV_N_MONT` multiply: `|w| <= 256 * Q = 2.145e9 < 2^31 - 1` (since inputs are in `[0, Q)`
    /// or `(-Q, Q)`, wait: after 8 doublings `256 * (Q - 1) = 2,145,386,496 < 2,147,483,647 = i32::MAX`!).
    /// To keep plenty of signed headroom even for arbitrary inputs in `[-Q, Q]`, we do one Barrett reduce after `len = 16`
    /// or simply note that `inv_ntt` inputs are in `[0, Q)` so `256 * (Q - 1) < i32::MAX` always holds; wait: `a - b`
    /// is multiplied by `z` and Montgomery-reduced back to `(-Q, Q)`, so only `a + b` grows (doubling per layer: max
    /// `2^8 * Q` if every `a, b` stayed max, and in fact `w[j]` after 7 layers is `<= 128*Q` -> after 8th `<= 256*Q`,
    /// which fits in `i32` for `w[j] in [0, Q)` and `t in (-Q, Q)` since `128*Q + Q < 2^31`... actually `256*Q = 2,145,386,752 < 2,147,483,647`!).
    /// And `mul_mod_mont_x4(v, inv_n)` accepts any `i32` (exact since `|v * inv_n| < 2^31 * Q`) and produces `[0, Q)` directly!
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn inv_ntt(f: &[i32; N]) -> [i32; N] {
        unsafe {
            let mut w = *f;
            let mut m = N;
            // len = 1
            {
                let mut start = 0usize;
                while start < N {
                    let z_arr = [
                        Q - super::ZETAS_MONT[m - 1],
                        Q - super::ZETAS_MONT[m - 2],
                        Q - super::ZETAS_MONT[m - 3],
                        Q - super::ZETAS_MONT[m - 4],
                    ];
                    let zq_arr = [
                        super::INV_ZETAS_QINV[m - 1],
                        super::INV_ZETAS_QINV[m - 2],
                        super::INV_ZETAS_QINV[m - 3],
                        super::INV_ZETAS_QINV[m - 4],
                    ];
                    m -= 4;
                    let z_vec = vld1q_s32(z_arr.as_ptr());
                    let zq_vec = vld1q_s32(zq_arr.as_ptr());
                    let v0 = vld1q_s32(w.as_ptr().add(start));
                    let v1 = vld1q_s32(w.as_ptr().add(start + 4));
                    let a = vuzp1q_s32(v0, v1);
                    let b = vuzp2q_s32(v0, v1);
                    let sum = vaddq_s32(a, b);
                    let diff = mul_mont_lazy_x4_precomp(vsubq_s32(a, b), z_vec, zq_vec);
                    vst1q_s32(w.as_mut_ptr().add(start), vzip1q_s32(sum, diff));
                    vst1q_s32(w.as_mut_ptr().add(start + 4), vzip2q_s32(sum, diff));
                    start += 8;
                }
            }
            // len = 2
            {
                let mut start = 0usize;
                while start < N {
                    let z0 = Q - super::ZETAS_MONT[m - 1];
                    let z1 = Q - super::ZETAS_MONT[m - 2];
                    let zq0 = super::INV_ZETAS_QINV[m - 1];
                    let zq1 = super::INV_ZETAS_QINV[m - 2];
                    m -= 2;
                    let z_arr = [z0, z0, z1, z1];
                    let zq_arr = [zq0, zq0, zq1, zq1];
                    let z_vec = vld1q_s32(z_arr.as_ptr());
                    let zq_vec = vld1q_s32(zq_arr.as_ptr());
                    let v0 = vld1q_s32(w.as_ptr().add(start));
                    let v1 = vld1q_s32(w.as_ptr().add(start + 4));
                    let a = vcombine_s32(vget_low_s32(v0), vget_low_s32(v1));
                    let b = vcombine_s32(vget_high_s32(v0), vget_high_s32(v1));
                    let sum = vaddq_s32(a, b);
                    let diff = mul_mont_lazy_x4_precomp(vsubq_s32(a, b), z_vec, zq_vec);
                    vst1q_s32(w.as_mut_ptr().add(start), vcombine_s32(vget_low_s32(sum), vget_low_s32(diff)));
                    vst1q_s32(w.as_mut_ptr().add(start + 4), vcombine_s32(vget_high_s32(sum), vget_high_s32(diff)));
                    start += 8;
                }
            }
            let mut len = 4usize;
            while len < N {
                let mut start = 0usize;
                while start < N {
                    m -= 1;
                    let z_vec = vdupq_n_s32(Q - super::ZETAS_MONT[m]);
                    let zq_vec = vdupq_n_s32(super::INV_ZETAS_QINV[m]);
                    let mut j = start;
                    let end = start + len;
                    while j < end {
                        let wj = vld1q_s32(w.as_ptr().add(j));
                        let wjl = vld1q_s32(w.as_ptr().add(j + len));
                        vst1q_s32(w.as_mut_ptr().add(j), vaddq_s32(wj, wjl));
                        vst1q_s32(w.as_mut_ptr().add(j + len), mul_mont_lazy_x4_precomp(vsubq_s32(wj, wjl), z_vec, zq_vec));
                        j += 4;
                    }
                    start += 2 * len;
                }
                len <<= 1;
            }
            // Final scale by INV_N_MONT and canonicalize into [0, Q).
            let inv_n = vdupq_n_s32(super::INV_N_MONT);
            let inv_nq = vdupq_n_s32(super::INV_N_QINV);
            let mut i = 0usize;
            while i < N {
                let v = vld1q_s32(w.as_ptr().add(i));
                vst1q_s32(w.as_mut_ptr().add(i), mul_mod_mont_x4_precomp(v, inv_n, inv_nq));
                i += 4;
            }
            w
        }
    }

    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_mul_ntt_mont(a: &[i32; N], b_mont: &[i32; N]) -> [i32; N] {
        unsafe {
            let mut out = [0i32; N];
            let mut i = 0usize;
            while i < N {
                let va = vld1q_s32(a.as_ptr().add(i));
                let vb = vld1q_s32(b_mont.as_ptr().add(i));
                vst1q_s32(out.as_mut_ptr().add(i), mul_mod_mont_x4(va, vb));
                i += 4;
            }
            out
        }
    }

    #[target_feature(enable = "neon")]
    pub(super) unsafe fn mat_vec_mul_ntt_into(a_hat_mont: &[Vec<[i32; N]>], v_hat: &[[i32; N]], out: &mut [[i32; N]]) {
        unsafe {
            for (r, row) in a_hat_mont.iter().enumerate() {
                let dst = &mut out[r];
                let mut i = 0usize;
                while i < N {
                    let mut acc_lo = vdupq_n_s64(0);
                    let mut acc_hi = vdupq_n_s64(0);
                    for (s, a_rs) in row.iter().enumerate() {
                        let av = vld1q_s32(a_rs.as_ptr().add(i));
                        let vv = vld1q_s32(v_hat[s].as_ptr().add(i));
                        acc_lo = vmlal_s32(acc_lo, vget_low_s32(av), vget_low_s32(vv));
                        acc_hi = vmlal_high_s32(acc_hi, av, vv);
                    }
                    vst1q_s32(dst.as_mut_ptr().add(i), mont_reduce_x4(acc_lo, acc_hi));
                    i += 4;
                }
            }
        }
    }

    #[inline(always)]
    unsafe fn decompose_x4(r: int32x4_t, gamma2: i32) -> (int32x4_t, int32x4_t) {
        unsafe {
            let r1_init = vshrq_n_s32::<7>(vaddq_s32(r, vdupq_n_s32(127)));
            let r1 = if gamma2 == (Q - 1) / 32 {
                let t = vshrq_n_s32::<22>(vmlaq_n_s32(vdupq_n_s32(1 << 21), r1_init, 1025));
                vandq_s32(t, vdupq_n_s32(15))
            } else {
                let t = vshrq_n_s32::<24>(vmlaq_n_s32(vdupq_n_s32(1 << 23), r1_init, 11275));
                let gt43 = vreinterpretq_s32_u32(vcgtq_s32(t, vdupq_n_s32(43)));
                vbicq_s32(t, gt43)
            };
            let r0_raw = vmlsq_n_s32(r, r1, 2 * gamma2);
            let gt_half = vreinterpretq_s32_u32(vcgtq_s32(r0_raw, vdupq_n_s32((Q - 1) / 2)));
            let r0 = vsubq_s32(r0_raw, vandq_s32(gt_half, vdupq_n_s32(Q)));
            (r1, r0)
        }
    }

    /// Vectorized `w1[i] = high_bits(w[i], gamma2)` for `w[i] in [0, Q)`.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_high_bits(w: &[i32; N], gamma2: i32, out: &mut [i32; N]) {
        unsafe {
            let mut i = 0usize;
            if gamma2 == (Q - 1) / 32 {
                let c127 = vdupq_n_s32(127);
                let c21 = vdupq_n_s32(1 << 21);
                let c15 = vdupq_n_s32(15);
                while i < N {
                    let r = vld1q_s32(w.as_ptr().add(i));
                    let r1 = vshrq_n_s32::<7>(vaddq_s32(r, c127));
                    let t = vshrq_n_s32::<22>(vmlaq_n_s32(c21, r1, 1025));
                    vst1q_s32(out.as_mut_ptr().add(i), vandq_s32(t, c15));
                    i += 4;
                }
            } else {
                let c127 = vdupq_n_s32(127);
                let c23 = vdupq_n_s32(1 << 23);
                let c43 = vdupq_n_s32(43);
                while i < N {
                    let r = vld1q_s32(w.as_ptr().add(i));
                    let r1 = vshrq_n_s32::<7>(vaddq_s32(r, c127));
                    let t = vshrq_n_s32::<24>(vmlaq_n_s32(c23, r1, 11275));
                    let gt43 = vreinterpretq_s32_u32(vcgtq_s32(t, c43));
                    vst1q_s32(out.as_mut_ptr().add(i), vbicq_s32(t, gt43));
                    i += 4;
                }
            }
        }
    }

    /// Vectorized `z[i] = y[i] + mod_pm_q(cs1[i])`, returning `true` if `||z||_inf >= z_bound`.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_add_check_z(y: &[i32; N], cs1: &[i32; N], z: &mut [i32; N], z_bound: i32) -> bool {
        unsafe {
            let half_q = vdupq_n_s32(Q / 2);
            let q_vec = vdupq_n_s32(Q);
            let mut max_abs = vdupq_n_s32(0);
            let mut i = 0usize;
            while i < N {
                let vy = vld1q_s32(y.as_ptr().add(i));
                let vc = vld1q_s32(cs1.as_ptr().add(i));
                let gt = vreinterpretq_s32_u32(vcgtq_s32(vc, half_q));
                let vc_pm = vsubq_s32(vc, vandq_s32(gt, q_vec));
                let vz = vaddq_s32(vy, vc_pm);
                vst1q_s32(z.as_mut_ptr().add(i), vz);
                max_abs = vmaxq_s32(max_abs, vabsq_s32(vz));
                i += 4;
            }
            vmaxvq_s32(max_abs) >= z_bound
        }
    }

    /// Vectorized `diff = sub_mod(w, cs2)`, `(hi, lo) = decompose(diff, gamma2)`, returning `true` if `||lo||_inf >= r0_bound`.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_sub_decompose_check(
        w: &[i32; N],
        cs2: &[i32; N],
        gamma2: i32,
        r0_bound: i32,
        diff_out: &mut [i32; N],
        hi_out: &mut [i32; N],
    ) -> bool {
        unsafe {
            let q_vec = vdupq_n_s32(Q);
            let mut max_abs = vdupq_n_s32(0);
            let mut i = 0usize;
            while i < N {
                let vw = vld1q_s32(w.as_ptr().add(i));
                let vc = vld1q_s32(cs2.as_ptr().add(i));
                let d = vsubq_s32(vw, vc);
                let lt = vreinterpretq_s32_u32(vcltzq_s32(d));
                let diff = vaddq_s32(d, vandq_s32(lt, q_vec));
                vst1q_s32(diff_out.as_mut_ptr().add(i), diff);
                let (r1, r0) = decompose_x4(diff, gamma2);
                vst1q_s32(hi_out.as_mut_ptr().add(i), r1);
                max_abs = vmaxq_s32(max_abs, vabsq_s32(r0));
                i += 4;
            }
            vmaxvq_s32(max_abs) >= r0_bound
        }
    }

    /// Vectorized `ct0 = mod_pm_q(raw)`, checking `||ct0||_inf >= gamma2`; if ok, computes hints `high_bits(w_minus_cs2 + ct0) != w_minus_cs2_hi`.
    /// Returns `None` if `||ct0||_inf >= gamma2`, else `Some(row_hint_weight)`.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_ct0_and_hints(
        raw: &[i32; N],
        w_minus_cs2: &[i32; N],
        w_minus_cs2_hi: &[i32; N],
        gamma2: i32,
        h_out: &mut [bool; N],
    ) -> Option<usize> {
        unsafe {
            let half_q = vdupq_n_s32(Q / 2);
            let q_vec = vdupq_n_s32(Q);
            let mut max_abs = vdupq_n_s32(0);
            let mut ct0 = [0i32; N];
            let mut i = 0usize;
            while i < N {
                let vr = vld1q_s32(raw.as_ptr().add(i));
                let gt = vreinterpretq_s32_u32(vcgtq_s32(vr, half_q));
                let v = vsubq_s32(vr, vandq_s32(gt, q_vec));
                vst1q_s32(ct0.as_mut_ptr().add(i), v);
                max_abs = vmaxq_s32(max_abs, vabsq_s32(v));
                i += 4;
            }
            if vmaxvq_s32(max_abs) >= gamma2 {
                return None;
            }
            let mut weight = 0usize;
            i = 0;
            while i < N {
                let s = vaddq_s32(vld1q_s32(w_minus_cs2.as_ptr().add(i)), vld1q_s32(ct0.as_ptr().add(i)));
                let lt = vreinterpretq_s32_u32(vcltzq_s32(s));
                let s = vaddq_s32(s, vandq_s32(lt, q_vec));
                let ge = vreinterpretq_s32_u32(vcgeq_s32(s, q_vec));
                let r_arg = vsubq_s32(s, vandq_s32(ge, q_vec));
                let (hi_new, _) = decompose_x4(r_arg, gamma2);
                let hi_old = vld1q_s32(w_minus_cs2_hi.as_ptr().add(i));
                let eq = vceqq_s32(hi_new, hi_old);
                let neq_mask = vmvnq_u32(eq);
                if vmaxvq_u32(neq_mask) == 0 {
                    h_out[i] = false;
                    h_out[i + 1] = false;
                    h_out[i + 2] = false;
                    h_out[i + 3] = false;
                } else {
                    let mut tmp = [0u32; 4];
                    vst1q_u32(tmp.as_mut_ptr(), neq_mask);
                    for k in 0..4 {
                        let flag = tmp[k] != 0;
                        h_out[i + k] = flag;
                        weight += usize::from(flag);
                    }
                }
                i += 4;
            }
            Some(weight)
        }
    }

    /// Fused `out[i] = sub_mod(az[i], mul_mod_mont(c[i], t1_mont[i]))` for ML-DSA verification.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_sub_mul_ntt_mont(az: &[i32; N], c: &[i32; N], t1_mont: &[i32; N]) -> [i32; N] {
        unsafe {
            let q_vec = vdupq_n_s32(Q);
            let mut out = [0i32; N];
            let mut i = 0usize;
            while i < N {
                let vaz = vld1q_s32(az.as_ptr().add(i));
                let vc = vld1q_s32(c.as_ptr().add(i));
                let vt = vld1q_s32(t1_mont.as_ptr().add(i));
                let prod = mul_mod_mont_x4(vc, vt);
                let d = vsubq_s32(vaz, prod);
                let lt = vreinterpretq_s32_u32(vcltzq_s32(d));
                vst1q_s32(out.as_mut_ptr().add(i), vaddq_s32(d, vandq_s32(lt, q_vec)));
                i += 4;
            }
            out
        }
    }
}

/// Forward NTT (FIPS 204 Algorithm 41). Expects inputs in `[0, Q)`.
fn ntt(f: &Poly) -> Poly {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on aarch64.
        unsafe { neon::ntt(f) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        ntt_scalar(f)
    }
}

#[cfg(any(not(target_arch = "aarch64"), test))]
fn ntt_scalar(f: &Poly) -> Poly {
    let mut w = *f;
    let mut m = 0usize;
    let mut len = 128usize;
    while len >= 1 {
        let mut start = 0usize;
        while start < N {
            m += 1;
            let z = ZETAS_MONT[m];
            for j in start..start + len {
                let t = mul_mod_mont(w[j + len], z);
                w[j + len] = sub_mod(w[j], t);
                w[j] = add_mod(w[j], t);
            }
            start += 2 * len;
        }
        len >>= 1;
    }
    w
}

/// Inverse NTT (FIPS 204 Algorithm 42). Returns coefficients in `[0, Q)`.
fn inv_ntt(f: &Poly) -> Poly {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on aarch64.
        unsafe { neon::inv_ntt(f) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        inv_ntt_scalar(f)
    }
}

#[cfg(any(not(target_arch = "aarch64"), test))]
fn inv_ntt_scalar(f: &Poly) -> Poly {
    let mut w = *f;
    let mut m = N;
    let mut len = 1usize;
    while len < N {
        let mut start = 0usize;
        while start < N {
            m -= 1;
            let z = Q - ZETAS_MONT[m];
            for j in start..start + len {
                let t = w[j];
                w[j] = add_mod(t, w[j + len]);
                w[j + len] = mul_mod_mont(sub_mod(t, w[j + len]), z);
            }
            start += 2 * len;
        }
        len <<= 1;
    }
    for c in &mut w {
        *c = mul_mod_mont(*c, INV_N_MONT);
    }
    w
}

fn poly_from_signed(p: &Poly) -> Poly {
    let mut out = [0i32; N];
    for i in 0..N {
        out[i] = reduce_q(p[i]);
    }
    out
}

fn poly_to_mont(p: &mut Poly) {
    for c in p.iter_mut() {
        *c = to_mont(*c);
    }
}

fn poly_mul_ntt_mont(a: &Poly, b_mont: &Poly) -> Poly {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on aarch64.
        unsafe { neon::poly_mul_ntt_mont(a, b_mont) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut out = [0i32; N];
        for i in 0..N {
            out[i] = mul_mod_mont(a[i], b_mont[i]);
        }
        out
    }
}

fn poly_add_mod(a: &Poly, b: &Poly) -> Poly {
    let mut out = [0i32; N];
    for i in 0..N {
        out[i] = add_mod(a[i], b[i]);
    }
    out
}

/// Forward NTT accepting signed coefficients in `[-Q, Q]` directly on aarch64 (no `poly_from_signed` copy).
#[inline]
fn ntt_signed(f: &Poly) -> Poly {
    #[cfg(target_arch = "aarch64")]
    {
        unsafe { neon::ntt(f) }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        ntt(&poly_from_signed(f))
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn poly_sub_mod(a: &Poly, b: &Poly) -> Poly {
    let mut out = [0i32; N];
    for i in 0..N {
        out[i] = sub_mod(a[i], b[i]);
    }
    out
}

fn mat_vec_mul_ntt_into(a_hat_mont: &[Vec<Poly>], v_hat: &[Poly], out: &mut [Poly]) {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on aarch64.
        unsafe { neon::mat_vec_mul_ntt_into(a_hat_mont, v_hat, out) };
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        mat_vec_mul_ntt_into_scalar(a_hat_mont, v_hat, out);
    }
}

#[cfg(any(not(target_arch = "aarch64"), test))]
fn mat_vec_mul_ntt_into_scalar(a_hat_mont: &[Vec<Poly>], v_hat: &[Poly], out: &mut [Poly]) {
    for (r, row) in a_hat_mont.iter().enumerate() {
        let mut acc = [0i64; N];
        for (s, a_rs) in row.iter().enumerate() {
            let v = &v_hat[s];
            for i in 0..N {
                acc[i] += (a_rs[i] as i64) * (v[i] as i64);
            }
        }
        let dst = &mut out[r];
        for i in 0..N {
            dst[i] = mont_reduce(acc[i]);
        }
    }
}

fn mat_vec_mul_ntt(a_hat_mont: &[Vec<Poly>], v_hat: &[Poly]) -> Vec<Poly> {
    let mut out = vec![[0i32; N]; a_hat_mont.len()];
    mat_vec_mul_ntt_into(a_hat_mont, v_hat, &mut out);
    out
}

fn inf_norm(polys: &[Poly]) -> i32 {
    let mut max = 0i32;
    for p in polys {
        for &c in p {
            let a = c.abs();
            if a > max {
                max = a;
            }
        }
    }
    max
}

// ----- Rounding & hints (FIPS 204 Algorithms 35-40) ------------------------

#[inline(always)]
fn power2round(r: i32) -> (i32, i32) {
    let r = reduce_q(r);
    let r1 = (r + (1 << (D - 1)) - 1) >> D;
    (r1, r - (r1 << D))
}

#[inline(always)]
fn decompose(r: i32, gamma2: i32) -> (i32, i32) {
    let r = reduce_q(r);
    let mut r1 = (r + 127) >> 7;
    if gamma2 == (Q - 1) / 32 {
        r1 = (r1 * 1025 + (1 << 21)) >> 22;
        r1 &= 15;
    } else {
        r1 = (r1 * 11275 + (1 << 23)) >> 24;
        r1 ^= ((43 - r1) >> 31) & r1;
    }
    let mut r0 = r - r1 * 2 * gamma2;
    r0 -= (((Q - 1) / 2 - r0) >> 31) & Q;
    (r1, r0)
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn mod_pm_q(r: i32) -> i32 {
    if r > Q / 2 { r - Q } else { r }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn high_bits(r: i32, gamma2: i32) -> i32 {
    decompose(r, gamma2).0
}

#[inline(always)]
fn use_hint(h: bool, r: i32, gamma2: i32) -> i32 {
    let (r1, r0) = decompose(r, gamma2);
    if !h {
        return r1;
    }
    if gamma2 == (Q - 1) / 32 {
        if r0 > 0 { (r1 + 1) & 15 } else { (r1 - 1) & 15 }
    } else if r0 > 0 {
        if r1 == 43 { 0 } else { r1 + 1 }
    } else if r1 == 0 {
        43
    } else {
        r1 - 1
    }
}

// ----- SHAKE helpers & sampling (FIPS 204 Algorithms 29-34) ----------------

fn shake256_parts(parts: &[&[u8]], length: usize) -> Vec<u8> {
    let mut s = keccak::Sponge::shake256();
    for part in parts {
        s.absorb(part);
    }
    s.finish_shake();
    let mut out = vec![0u8; length];
    s.squeeze(&mut out);
    out
}

/// Algorithm 29: SampleInBall(rho).
fn sample_in_ball(rho: &[u8], tau: usize) -> Poly {
    let mut s = keccak::Sponge::shake256();
    s.absorb(rho);
    s.finish_shake();
    let mut sign_bytes = [0u8; 8];
    s.squeeze(&mut sign_bytes);
    let signs = u64::from_le_bytes(sign_bytes);
    let mut c = [0i32; N];
    let mut byte = [0u8; 1];
    for i in (N - tau)..N {
        let j = loop {
            s.squeeze(&mut byte);
            if (byte[0] as usize) <= i {
                break byte[0] as usize;
            }
        };
        c[i] = c[j];
        let bit = (signs >> (i + tau - N)) & 1;
        c[j] = if bit == 1 { -1 } else { 1 };
    }
    c
}

/// Algorithm 30 & 32: ExpandA(rho), sampling pairs of polynomials in lockstep with `SpongeX2`.
fn expand_a(rho: &[u8; 32], k: usize, l: usize) -> Vec<Vec<Poly>> {
    let mut a = vec![vec![[0i32; N]; l]; k];
    let total = k * l;
    let mut buf0 = [0u8; 168];
    let mut buf1 = [0u8; 168];
    let mut idx = 0usize;
    while idx + 1 < total {
        let (r0, s0) = (idx / l, idx % l);
        let (r1, s1) = ((idx + 1) / l, (idx + 1) % l);
        let mut sx2 = keccak::SpongeX2::shake128();
        sx2.absorb_same(rho);
        sx2.absorb_pair(&[s0 as u8, r0 as u8], &[s1 as u8, r1 as u8]);
        sx2.finish_shake();
        let mut j0 = 0usize;
        let mut j1 = 0usize;
        while j0 < N || j1 < N {
            sx2.squeeze_block(&mut buf0, &mut buf1);
            if j0 < N {
                let dst = &mut a[r0][s0];
                for chunk in buf0.chunks_exact(3) {
                    let z = (chunk[0] as u32) | ((chunk[1] as u32) << 8) | (((chunk[2] & 0x7f) as u32) << 16);
                    if z < Q as u32 {
                        dst[j0] = to_mont(z as i32);
                        j0 += 1;
                        if j0 == N {
                            break;
                        }
                    }
                }
            }
            if j1 < N {
                let dst = &mut a[r1][s1];
                for chunk in buf1.chunks_exact(3) {
                    let z = (chunk[0] as u32) | ((chunk[1] as u32) << 8) | (((chunk[2] & 0x7f) as u32) << 16);
                    if z < Q as u32 {
                        dst[j1] = to_mont(z as i32);
                        j1 += 1;
                        if j1 == N {
                            break;
                        }
                    }
                }
            }
        }
        idx += 2;
    }
    if idx < total {
        let (r, s) = (idx / l, idx % l);
        let mut sponge = keccak::Sponge::shake128();
        sponge.absorb(rho);
        sponge.absorb(&[s as u8, r as u8]);
        sponge.finish_shake();
        let mut j = 0usize;
        while j < N {
            sponge.squeeze(&mut buf0);
            for chunk in buf0.chunks_exact(3) {
                let z = (chunk[0] as u32) | ((chunk[1] as u32) << 8) | (((chunk[2] & 0x7f) as u32) << 16);
                if z < Q as u32 {
                    a[r][s][j] = to_mont(z as i32);
                    j += 1;
                    if j == N {
                        break;
                    }
                }
            }
        }
    }
    a
}

#[inline(always)]
fn coef_from_half_byte(b: u8, eta: i32) -> Option<i32> {
    if eta == 2 {
        (b < 15).then(|| 2 - (b % 5) as i32)
    } else {
        (b < 9).then(|| 4 - b as i32)
    }
}

/// Algorithm 31: RejBoundedPoly(rho', counter) for a single polynomial.
fn rej_bounded_poly(rho_prime: &[u8; 64], counter: u16, eta: i32) -> Poly {
    let mut sponge = keccak::Sponge::shake256();
    sponge.absorb(rho_prime);
    sponge.absorb(&counter.to_le_bytes());
    sponge.finish_shake();
    let mut out = [0i32; N];
    let mut j = 0usize;
    let mut buf = [0u8; 136];
    while j < N {
        sponge.squeeze(&mut buf);
        for &byte in &buf {
            if let Some(z0) = coef_from_half_byte(byte & 0x0f, eta) {
                out[j] = z0;
                j += 1;
                if j == N {
                    break;
                }
            }
            if let Some(z1) = coef_from_half_byte(byte >> 4, eta) {
                out[j] = z1;
                j += 1;
                if j == N {
                    break;
                }
            }
        }
    }
    out
}

/// Pairwise RejBoundedPoly via `SpongeX2`.
fn rej_bounded_poly_x2(rho_prime: &[u8; 64], c0: u16, c1: u16, eta: i32) -> (Poly, Poly) {
    let mut sx2 = keccak::SpongeX2::shake256();
    sx2.absorb_same(rho_prime);
    sx2.absorb_pair(&c0.to_le_bytes(), &c1.to_le_bytes());
    sx2.finish_shake();
    let mut out0 = [0i32; N];
    let mut out1 = [0i32; N];
    let mut j0 = 0usize;
    let mut j1 = 0usize;
    let mut buf0 = [0u8; 136];
    let mut buf1 = [0u8; 136];
    while j0 < N || j1 < N {
        sx2.squeeze_block(&mut buf0, &mut buf1);
        if j0 < N {
            for &byte in &buf0 {
                if let Some(z0) = coef_from_half_byte(byte & 0x0f, eta) {
                    out0[j0] = z0;
                    j0 += 1;
                    if j0 == N {
                        break;
                    }
                }
                if let Some(z1) = coef_from_half_byte(byte >> 4, eta) {
                    out0[j0] = z1;
                    j0 += 1;
                    if j0 == N {
                        break;
                    }
                }
            }
        }
        if j1 < N {
            for &byte in &buf1 {
                if let Some(z0) = coef_from_half_byte(byte & 0x0f, eta) {
                    out1[j1] = z0;
                    j1 += 1;
                    if j1 == N {
                        break;
                    }
                }
                if let Some(z1) = coef_from_half_byte(byte >> 4, eta) {
                    out1[j1] = z1;
                    j1 += 1;
                    if j1 == N {
                        break;
                    }
                }
            }
        }
    }
    (out0, out1)
}

/// Algorithm 33: ExpandS(rho'), sampling pairs via `SpongeX2`.
fn expand_s(rho_prime: &[u8; 64], p: &Params) -> (Vec<Poly>, Vec<Poly>) {
    let total = p.l + p.k;
    let mut all = vec![[0i32; N]; total];
    let mut i = 0usize;
    while i + 1 < total {
        let (p0, p1) = rej_bounded_poly_x2(rho_prime, i as u16, (i + 1) as u16, p.eta);
        all[i] = p0;
        all[i + 1] = p1;
        i += 2;
    }
    if i < total {
        all[i] = rej_bounded_poly(rho_prime, i as u16, p.eta);
    }
    let s2 = all.split_off(p.l);
    (all, s2)
}

/// Algorithm 34: ExpandMask(rho'', mu) into preallocated `out`, batched 2x via `SpongeX2`.
fn expand_mask_into(rho_pp: &[u8; 64], mu: u16, p: &Params, out: &mut [Poly]) {
    let byte_len = 32 * p.gamma1_bits;
    let mut v0 = [0u8; 640];
    let mut v1 = [0u8; 640];
    let mut r = 0usize;
    while r + 1 < out.len() {
        let mut sx2 = keccak::SpongeX2::shake256();
        sx2.absorb_same(rho_pp);
        sx2.absorb_pair(&mu.wrapping_add(r as u16).to_le_bytes(), &mu.wrapping_add((r + 1) as u16).to_le_bytes());
        sx2.finish_shake();
        sx2.squeeze(&mut v0[..byte_len], &mut v1[..byte_len]);
        out[r] = bit_unpack_gamma1(&v0[..byte_len], p.gamma1, p.gamma1_bits);
        out[r + 1] = bit_unpack_gamma1(&v1[..byte_len], p.gamma1, p.gamma1_bits);
        r += 2;
    }
    if r < out.len() {
        let mut s = keccak::Sponge::shake256();
        s.absorb(rho_pp);
        s.absorb(&mu.wrapping_add(r as u16).to_le_bytes());
        s.finish_shake();
        s.squeeze(&mut v0[..byte_len]);
        out[r] = bit_unpack_gamma1(&v0[..byte_len], p.gamma1, p.gamma1_bits);
    }
}

/// Specialized fast unpack for gamma1 (18-bit or 20-bit) directly into signed Poly.
fn bit_unpack_gamma1(v: &[u8], gamma1: i32, bits: usize) -> Poly {
    let mut out = [0i32; N];
    if bits == 20 {
        // 2 coefficients = 5 bytes
        for i in 0..(N / 2) {
            let b = &v[i * 5..i * 5 + 5];
            let c0 = (b[0] as u32) | ((b[1] as u32) << 8) | (((b[2] & 0x0f) as u32) << 16);
            let c1 = ((b[2] >> 4) as u32) | ((b[3] as u32) << 4) | ((b[4] as u32) << 12);
            out[2 * i] = gamma1 - c0 as i32;
            out[2 * i + 1] = gamma1 - c1 as i32;
        }
    } else if bits == 18 {
        // 4 coefficients = 9 bytes
        for i in 0..(N / 4) {
            let b = &v[i * 9..i * 9 + 9];
            let c0 = (b[0] as u32) | ((b[1] as u32) << 8) | (((b[2] & 0x03) as u32) << 16);
            let c1 = ((b[2] >> 2) as u32) | ((b[3] as u32) << 6) | (((b[4] & 0x0f) as u32) << 14);
            let c2 = ((b[4] >> 4) as u32) | ((b[5] as u32) << 4) | (((b[6] & 0x3f) as u32) << 12);
            let c3 = ((b[6] >> 6) as u32) | ((b[7] as u32) << 2) | ((b[8] as u32) << 10);
            out[4 * i] = gamma1 - c0 as i32;
            out[4 * i + 1] = gamma1 - c1 as i32;
            out[4 * i + 2] = gamma1 - c2 as i32;
            out[4 * i + 3] = gamma1 - c3 as i32;
        }
    } else {
        return bit_unpack(v, gamma1, bits);
    }
    out
}

// ----- Bit packing & encoding (FIPS 204 Algorithms 16-28) ------------------

/// Packs 256 unsigned values of `bits` bits each into `32 * bits` bytes (little-endian bitstream).
fn pack_unsigned(vals: &[u32; N], bits: usize, out: &mut Vec<u8>) {
    let mut acc = 0u64;
    let mut acc_bits = 0usize;
    for &v in vals {
        acc |= (v as u64) << acc_bits;
        acc_bits += bits;
        while acc_bits >= 8 {
            out.push((acc & 0xff) as u8);
            acc >>= 8;
            acc_bits -= 8;
        }
    }
}

/// Unpacks `32 * bits` bytes into 256 unsigned values of `bits` bits each.
fn unpack_unsigned(bytes: &[u8], bits: usize) -> [u32; N] {
    let mask = (1u64 << bits) - 1;
    let mut out = [0u32; N];
    let mut acc = 0u64;
    let mut acc_bits = 0usize;
    let mut pos = 0usize;
    for slot in &mut out {
        while acc_bits < bits {
            acc |= (bytes[pos] as u64) << acc_bits;
            pos += 1;
            acc_bits += 8;
        }
        *slot = (acc & mask) as u32;
        acc >>= bits;
        acc_bits -= bits;
    }
    out
}

/// Algorithm 16: SimpleBitPack(w, b).
fn simple_bit_pack(w: &Poly, bits: usize, out: &mut Vec<u8>) {
    let mut vals = [0u32; N];
    for i in 0..N {
        vals[i] = w[i] as u32;
    }
    pack_unsigned(&vals, bits, out);
}

/// Algorithm 18: SimpleBitUnpack(v, b).
fn simple_bit_unpack(v: &[u8], bits: usize) -> Poly {
    let vals = unpack_unsigned(v, bits);
    let mut out = [0i32; N];
    for i in 0..N {
        out[i] = vals[i] as i32;
    }
    out
}

/// Algorithm 17: BitPack(w, a, b) where each coefficient is stored as `b - w[i]` in `bits` bits.
fn bit_pack(w: &Poly, b: i32, bits: usize, out: &mut Vec<u8>) {
    let mut vals = [0u32; N];
    for i in 0..N {
        vals[i] = (b - w[i]) as u32;
    }
    pack_unsigned(&vals, bits, out);
}

/// Algorithm 19: BitUnpack(v, a, b).
fn bit_unpack(v: &[u8], b: i32, bits: usize) -> Poly {
    let vals = unpack_unsigned(v, bits);
    let mut out = [0i32; N];
    for i in 0..N {
        out[i] = b - vals[i] as i32;
    }
    out
}

/// Algorithm 20: HintBitPack(h).
fn hint_bit_pack(h: &[[bool; N]], omega: usize, out: &mut Vec<u8>) {
    let k = h.len();
    let start = out.len();
    out.resize(start + omega + k, 0);
    let y = &mut out[start..];
    let mut index = 0usize;
    for i in 0..k {
        for j in 0..N {
            if h[i][j] {
                y[index] = j as u8;
                index += 1;
            }
        }
        y[omega + i] = index as u8;
    }
}

/// Algorithm 22: pkEncode(rho, t1).
fn pk_encode(rho: &[u8; 32], t1: &[Poly]) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + 320 * t1.len());
    out.extend_from_slice(rho);
    for p in t1 {
        simple_bit_pack(p, 10, &mut out);
    }
    out
}

/// Algorithm 23: pkDecode(pk).
fn pk_decode(pk: &[u8], k: usize) -> ([u8; 32], Vec<Poly>) {
    let mut rho = [0u8; 32];
    rho.copy_from_slice(&pk[..32]);
    let t1 = (0..k).map(|i| simple_bit_unpack(&pk[32 + 320 * i..32 + 320 * (i + 1)], 10)).collect();
    (rho, t1)
}

/// Algorithm 24: skEncode(rho, K, tr, s1, s2, t0).
fn sk_encode(
    rho: &[u8; 32],
    k_seed: &[u8; 32],
    tr: &[u8; 64],
    s1: &[Poly],
    s2: &[Poly],
    t0: &[Poly],
    p: &Params,
) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(p.expanded));
    out.extend_from_slice(rho);
    out.extend_from_slice(k_seed);
    out.extend_from_slice(tr);
    for poly in s1 {
        bit_pack(poly, p.eta, p.eta_bits, &mut out);
    }
    for poly in s2 {
        bit_pack(poly, p.eta, p.eta_bits, &mut out);
    }
    for poly in t0 {
        bit_pack(poly, 1 << (D - 1), D as usize, &mut out);
    }
    out
}

/// Algorithm 28: w1Encode(w1) into `out` (fast specialized 4-bit and 6-bit packing).
fn w1_encode_into(w1: &[Poly], gamma2: i32, out: &mut Vec<u8>) {
    out.clear();
    if gamma2 == (Q - 1) / 32 {
        // 4 bits per coeff: 2 coeffs -> 1 byte (128 bytes/poly)
        out.reserve(128 * w1.len());
        for poly in w1 {
            for i in 0..(N / 2) {
                out.push(((poly[2 * i] & 0x0f) | ((poly[2 * i + 1] & 0x0f) << 4)) as u8);
            }
        }
    } else {
        // 6 bits per coeff: 4 coeffs -> 3 bytes (192 bytes/poly)
        out.reserve(192 * w1.len());
        for poly in w1 {
            for i in 0..(N / 4) {
                let c0 = poly[4 * i] as u32;
                let c1 = poly[4 * i + 1] as u32;
                let c2 = poly[4 * i + 2] as u32;
                let c3 = poly[4 * i + 3] as u32;
                out.push((c0 | (c1 << 6)) as u8);
                out.push(((c1 >> 2) | (c2 << 4)) as u8);
                out.push(((c2 >> 4) | (c3 << 2)) as u8);
            }
        }
    }
}

/// Algorithm 26: sigEncode(c_tilde, z, h).
fn sig_encode(c_tilde: &[u8], z: &[Poly], h: &[[bool; N]], p: &Params) -> Vec<u8> {
    let mut out = Vec::with_capacity(p.signature);
    out.extend_from_slice(c_tilde);
    for poly in z {
        bit_pack(poly, p.gamma1, p.gamma1_bits, &mut out);
    }
    hint_bit_pack(h, p.omega, &mut out);
    out
}

/// Algorithm 27: sigDecode(sigma).
fn sig_decode<'a>(sigma: &'a [u8], p: &Params) -> Option<(&'a [u8], [Poly; 8], [[bool; N]; 8])> {
    if sigma.len() != p.signature {
        return None;
    }
    let c_tilde = &sigma[..p.c_tilde_len];
    let z_poly_len = 32 * p.gamma1_bits;
    let mut pos = p.c_tilde_len;
    let mut z = [[0i32; N]; 8];
    for r in 0..p.l {
        z[r] = bit_unpack_gamma1(&sigma[pos..pos + z_poly_len], p.gamma1, p.gamma1_bits);
        pos += z_poly_len;
    }
    let h = hint_bit_unpack_arr(&sigma[pos..], p.omega, p.k)?;
    Some((c_tilde, z, h))
}

fn hint_bit_unpack_arr(y: &[u8], omega: usize, k: usize) -> Option<[[bool; N]; 8]> {
    if y.len() != omega + k {
        return None;
    }
    let mut h = [[false; N]; 8];
    let mut index = 0usize;
    for i in 0..k {
        let limit = y[omega + i] as usize;
        if limit < index || limit > omega {
            return None;
        }
        let first = index;
        while index < limit {
            if index > first && y[index - 1] >= y[index] {
                return None;
            }
            h[i][y[index] as usize] = true;
            index += 1;
        }
    }
    for &b in &y[index..omega] {
        if b != 0 {
            return None;
        }
    }
    Some(h)
}

// ----- Core ML-DSA operations (FIPS 204 Algorithms 1-3, 6-8) ---------------

pub(super) struct ExpandedKey {
    rho: [u8; 32],
    k_seed: [u8; 32],
    tr: [u8; 64],
    a_hat: Vec<Vec<Poly>>,
    s1: Vec<Poly>,
    s2: Vec<Poly>,
    t0: Vec<Poly>,
    s1_hat: Vec<Poly>,
    s2_hat: Vec<Poly>,
    t0_hat: Vec<Poly>,
    pk: Vec<u8>,
}

/// Algorithm 6: ML-DSA.KeyGen_internal(xi).
fn expand_seed(p: &Params, seed: &[u8]) -> JsResult<ExpandedKey> {
    if seed.len() != 32 {
        return Err(data_error("An ML-DSA seed must be 32 bytes"));
    }
    let expanded = Zeroizing::new(shake256_parts(&[seed, &[p.k as u8, p.l as u8]], 128));
    let mut rho = [0u8; 32];
    let mut rho_prime = Zeroizing::new([0u8; 64]);
    let mut k_seed = [0u8; 32];
    rho.copy_from_slice(&expanded[..32]);
    rho_prime.copy_from_slice(&expanded[32..96]);
    k_seed.copy_from_slice(&expanded[96..128]);

    let a_hat = expand_a(&rho, p.k, p.l);
    let (s1, s2) = expand_s(&rho_prime, p);
    let mut s1_hat: Vec<Poly> = s1.iter().map(|poly| ntt(&poly_from_signed(poly))).collect();
    let as1_hat = mat_vec_mul_ntt(&a_hat, &s1_hat);
    for poly in &mut s1_hat {
        poly_to_mont(poly);
    }

    let mut t1 = vec![[0i32; N]; p.k];
    let mut t0 = vec![[0i32; N]; p.k];
    for r in 0..p.k {
        let as1 = inv_ntt(&as1_hat[r]);
        let s2_mod = poly_from_signed(&s2[r]);
        let t = poly_add_mod(&as1, &s2_mod);
        for i in 0..N {
            let (hi, lo) = power2round(t[i]);
            t1[r][i] = hi;
            t0[r][i] = lo;
        }
    }
    let pk = pk_encode(&rho, &t1);
    let tr_vec = shake256_parts(&[&pk], 64);
    let mut tr = [0u8; 64];
    tr.copy_from_slice(&tr_vec);
    let s2_hat: Vec<Poly> = s2
        .iter()
        .map(|poly| {
            let mut h = ntt(&poly_from_signed(poly));
            poly_to_mont(&mut h);
            h
        })
        .collect();
    let t0_hat: Vec<Poly> = t0
        .iter()
        .map(|poly| {
            let mut h = ntt(&poly_from_signed(poly));
            poly_to_mont(&mut h);
            h
        })
        .collect();
    Ok(ExpandedKey { rho, k_seed, tr, a_hat, s1, s2, t0, s1_hat, s2_hat, t0_hat, pk })
}

/// Algorithm 7: ML-DSA.Sign_internal(sk, M', rnd) with streaming `mu`, stack workspace,
/// early-exit norm checks, and O(1) hint computation.
fn sign_internal(p: &Params, key: &ExpandedKey, message: &[u8], context: &[u8], rnd: &[u8; 32]) -> Vec<u8> {
    let a_hat = &key.a_hat;
    let s1_hat = &key.s1_hat;
    let s2_hat = &key.s2_hat;
    let t0_hat = &key.t0_hat;

    let prefix = [0u8, context.len() as u8];
    let mu = shake256_parts(&[&key.tr, &prefix, context, message], 64);
    let rho_pp_vec = Zeroizing::new(shake256_parts(&[&key.k_seed, rnd, &mu], 64));
    let mut rho_pp = Zeroizing::new([0u8; 64]);
    rho_pp.copy_from_slice(&rho_pp_vec);

    let mut y = [[0i32; N]; 8];
    let mut y_hat = [[0i32; N]; 8];
    let mut w_hat = [[0i32; N]; 8];
    let mut w = [[0i32; N]; 8];
    let mut w1 = [[0i32; N]; 8];
    let mut w1_bytes = Vec::with_capacity(192 * p.k);
    let mut c_tilde = [0u8; 64];
    let mut z = [[0i32; N]; 8];
    let mut w_minus_cs2 = [[0i32; N]; 8];
    let mut h = [[false; N]; 8];

    let z_bound = p.gamma1 - p.beta;
    let r0_bound = p.gamma2 - p.beta;

    let mut kappa = 0u16;
    'outer: loop {
        expand_mask_into(&rho_pp, kappa, p, &mut y[..p.l]);
        kappa = kappa.wrapping_add(p.l as u16);

        for r in 0..p.l {
            y_hat[r] = ntt_signed(&y[r]);
        }
        mat_vec_mul_ntt_into(a_hat, &y_hat[..p.l], &mut w_hat[..p.k]);
        for r in 0..p.k {
            w[r] = inv_ntt(&w_hat[r]);
            #[cfg(target_arch = "aarch64")]
            unsafe {
                neon::poly_high_bits(&w[r], p.gamma2, &mut w1[r]);
            }
            #[cfg(not(target_arch = "aarch64"))]
            for i in 0..N {
                w1[r][i] = high_bits(w[r][i], p.gamma2);
            }
        }
        w1_encode_into(&w1[..p.k], p.gamma2, &mut w1_bytes);
        {
            let mut s = keccak::Sponge::shake256();
            s.absorb(&mu);
            s.absorb(&w1_bytes);
            s.finish_shake();
            s.squeeze(&mut c_tilde[..p.c_tilde_len]);
        }
        let c = sample_in_ball(&c_tilde[..p.c_tilde_len], p.tau);
        let c_hat = ntt_signed(&c);

        // Early-exit per row on ||z||_inf >= gamma1 - beta
        for r in 0..p.l {
            let cs1 = inv_ntt(&poly_mul_ntt_mont(&c_hat, &s1_hat[r]));
            #[cfg(target_arch = "aarch64")]
            let bad = unsafe { neon::poly_add_check_z(&y[r], &cs1, &mut z[r], z_bound) };
            #[cfg(not(target_arch = "aarch64"))]
            let bad = {
                let mut b = false;
                for i in 0..N {
                    let v = y[r][i] + mod_pm_q(cs1[i]);
                    z[r][i] = v;
                    if v.abs() >= z_bound {
                        b = true;
                    }
                }
                b
            };
            if bad {
                continue 'outer;
            }
        }

        // Early-exit per row on ||LowBits(w - c*s2)||_inf >= gamma2 - beta
        let mut w_minus_cs2_hi = [[0i32; N]; 8];
        for r in 0..p.k {
            let cs2 = inv_ntt(&poly_mul_ntt_mont(&c_hat, &s2_hat[r]));
            #[cfg(target_arch = "aarch64")]
            let bad = unsafe {
                neon::poly_sub_decompose_check(&w[r], &cs2, p.gamma2, r0_bound, &mut w_minus_cs2[r], &mut w_minus_cs2_hi[r])
            };
            #[cfg(not(target_arch = "aarch64"))]
            let bad = {
                let mut b = false;
                for i in 0..N {
                    let diff = sub_mod(w[r][i], cs2[i]);
                    w_minus_cs2[r][i] = diff;
                    let (hi, lo) = decompose(diff, p.gamma2);
                    w_minus_cs2_hi[r][i] = hi;
                    if lo.abs() >= r0_bound {
                        b = true;
                    }
                }
                b
            };
            if bad {
                continue 'outer;
            }
        }

        let mut weight = 0usize;
        for r in 0..p.k {
            let raw = inv_ntt(&poly_mul_ntt_mont(&c_hat, &t0_hat[r]));
            #[cfg(target_arch = "aarch64")]
            {
                let Some(row_w) = (unsafe {
                    neon::poly_ct0_and_hints(&raw, &w_minus_cs2[r], &w_minus_cs2_hi[r], p.gamma2, &mut h[r])
                }) else {
                    continue 'outer;
                };
                weight += row_w;
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                let mut ct0 = [0i32; N];
                let mut bad = false;
                for i in 0..N {
                    let v = mod_pm_q(raw[i]);
                    ct0[i] = v;
                    if v.abs() >= p.gamma2 {
                        bad = true;
                    }
                }
                if bad {
                    continue 'outer;
                }
                h[r] = [false; N];
                for i in 0..N {
                    let r_arg = reduce_q(w_minus_cs2[r][i] + ct0[i]);
                    if high_bits(r_arg, p.gamma2) != w_minus_cs2_hi[r][i] {
                        h[r][i] = true;
                        weight += 1;
                    }
                }
            }
            if weight > p.omega {
                continue 'outer;
            }
        }

        return sig_encode(&c_tilde[..p.c_tilde_len], &z[..p.l], &h[..p.k], p);
    }
}

/// Algorithm 8: ML-DSA.Verify_internal(pk, M', sigma) with pre-expanded public key and zero-copy streaming `mu`.
fn verify_internal_expanded(
    p: &Params,
    key: &ExpandedPublicKey,
    message: &[u8],
    context: &[u8],
    sigma: &[u8],
) -> bool {
    if sigma.len() != p.signature {
        return false;
    }
    let Some((c_tilde, z, h)) = sig_decode(sigma, p) else {
        return false;
    };
    if inf_norm(&z[..p.l]) >= p.gamma1 - p.beta {
        return false;
    }

    let prefix = [0u8, context.len() as u8];
    let mu = shake256_parts(&[&key.tr, &prefix, context, message], 64);
    let c = sample_in_ball(c_tilde, p.tau);
    let c_hat = ntt_signed(&c);
    let mut z_hat = [[0i32; N]; 8];
    for r in 0..p.l {
        z_hat[r] = ntt_signed(&z[r]);
    }
    let mut az_hat = [[0i32; N]; 8];
    mat_vec_mul_ntt_into(&key.a_hat, &z_hat[..p.l], &mut az_hat[..p.k]);

    let mut w1_prime = [[0i32; N]; 8];
    for r in 0..p.k {
        #[cfg(target_arch = "aarch64")]
        let w_approx = {
            let diff = unsafe { neon::poly_sub_mul_ntt_mont(&az_hat[r], &c_hat, &key.t1_shifted_hat[r]) };
            inv_ntt(&diff)
        };
        #[cfg(not(target_arch = "aarch64"))]
        let w_approx = {
            let ct1_hat = poly_mul_ntt_mont(&c_hat, &key.t1_shifted_hat[r]);
            inv_ntt(&poly_sub_mod(&az_hat[r], &ct1_hat))
        };
        #[cfg(target_arch = "aarch64")]
        {
            unsafe { neon::poly_high_bits(&w_approx, p.gamma2, &mut w1_prime[r]) };
            for i in 0..N {
                if h[r][i] {
                    w1_prime[r][i] = use_hint(true, w_approx[i], p.gamma2);
                }
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        for i in 0..N {
            w1_prime[r][i] = use_hint(h[r][i], w_approx[i], p.gamma2);
        }
    }
    let mut w1_bytes = Vec::with_capacity(192 * p.k);
    w1_encode_into(&w1_prime[..p.k], p.gamma2, &mut w1_bytes);
    let mut c_tilde_prime = [0u8; 64];
    {
        let mut s = keccak::Sponge::shake256();
        s.absorb(&mu);
        s.absorb(&w1_bytes);
        s.finish_shake();
        s.squeeze(&mut c_tilde_prime[..p.c_tilde_len]);
    }
    keccak::equal(c_tilde, &c_tilde_prime[..p.c_tilde_len])
}

pub(super) struct ExpandedPublicKey {
    a_hat: Vec<Vec<Poly>>,
    tr: [u8; 64],
    t1_shifted_hat: Vec<Poly>,
}

pub(super) fn expand_public(name: &str, pk: &[u8]) -> JsResult<ExpandedPublicKey> {
    let p = params(name)?;
    if pk.len() != p.public {
        return Err(data_error("Invalid ML-DSA public key length"));
    }
    let (rho, t1) = pk_decode(pk, p.k);
    let a_hat = expand_a(&rho, p.k, p.l);
    let tr_vec = shake256_parts(&[pk], 64);
    let mut tr = [0u8; 64];
    tr.copy_from_slice(&tr_vec);
    let t1_shifted_hat = t1
        .iter()
        .map(|poly| {
            let mut shifted = [0i32; N];
            for i in 0..N {
                shifted[i] = poly[i] << D;
            }
            let mut h = ntt(&shifted);
            poly_to_mont(&mut h);
            h
        })
        .collect();
    Ok(ExpandedPublicKey { a_hat, tr, t1_shifted_hat })
}

// ----- Public API for lib.rs -----------------------------------------------

pub(super) fn random_seed() -> JsResult<Zeroizing<Vec<u8>>> {
    let mut seed = Zeroizing::new(vec![0u8; 32]);
    getrandom::fill(&mut seed).map_err(|e| operation_error(e.to_string()))?;
    Ok(seed)
}

pub(super) fn import_seed(seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    if seed.len() != 32 {
        return Err(data_error("An ML-DSA seed must be 32 bytes"));
    }
    Ok(Zeroizing::new(seed.to_vec()))
}

pub(super) fn public_of(name: &str, seed: &[u8]) -> JsResult<Vec<u8>> {
    Ok(expand_seed(params(name)?, seed)?.pk)
}

pub(super) fn check_public(name: &str, public: &[u8]) -> JsResult<()> {
    if public.len() != params(name)?.public {
        return Err(data_error("Invalid ML-DSA public key length"));
    }
    Ok(())
}

pub(super) fn expand_key(name: &str, seed: &[u8]) -> JsResult<ExpandedKey> {
    expand_seed(params(name)?, seed)
}

pub(super) fn sign_expanded(name: &str, key: &ExpandedKey, message: &[u8], context: &[u8]) -> JsResult<Vec<u8>> {
    let p = params(name)?;
    if context.len() > 255 {
        return Err(operation_error("The ML-DSA context must be at most 255 bytes"));
    }
    let mut rnd = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *rnd).map_err(|e| operation_error(e.to_string()))?;
    Ok(sign_internal(p, key, message, context, &rnd))
}

/// Algorithm 2: ML-DSA.Sign(sk, M, ctx) with hedged randomness.
#[cfg(test)]
pub(super) fn sign(name: &str, seed: &[u8], message: &[u8], context: &[u8]) -> JsResult<Vec<u8>> {
    let p = params(name)?;
    if context.len() > 255 {
        return Err(operation_error("The ML-DSA context must be at most 255 bytes"));
    }
    let key = expand_seed(p, seed)?;
    let mut rnd = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *rnd).map_err(|e| operation_error(e.to_string()))?;
    Ok(sign_internal(p, &key, message, context, &rnd))
}

pub(super) fn verify_expanded(
    name: &str,
    key: &ExpandedPublicKey,
    signature: &[u8],
    message: &[u8],
    context: &[u8],
) -> JsResult<bool> {
    let p = params(name)?;
    if context.len() > 255 {
        return Err(operation_error("The ML-DSA context must be at most 255 bytes"));
    }
    Ok(verify_internal_expanded(p, key, message, context, signature))
}

/// Algorithm 3: ML-DSA.Verify(pk, M, sigma, ctx).
#[cfg(test)]
pub(super) fn verify(name: &str, public: &[u8], signature: &[u8], message: &[u8], context: &[u8]) -> JsResult<bool> {
    let key = expand_public(name, public)?;
    verify_expanded(name, &key, signature, message, context)
}

// ----- DER (RFC 9881) ------------------------------------------------------

fn oid(name: &str) -> JsResult<ObjectIdentifier> {
    let text = format!("2.16.840.1.101.3.4.3.{}", params(name)?.arc);
    ObjectIdentifier::new(&text).map_err(|_| data_error("Invalid algorithm identifier"))
}

fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n if n < 0x80 => out.push(n as u8),
        n if n < 0x100 => out.extend_from_slice(&[0x81, n as u8]),
        n => out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(content);
    out
}

fn algorithm_identifier(name: &str) -> JsResult<Vec<u8>> {
    Ok(der(0x30, &der(0x06, oid(name)?.as_bytes())))
}

pub(super) fn spki(name: &str, public: &[u8]) -> JsResult<Vec<u8>> {
    let mut bits = vec![0u8];
    bits.extend_from_slice(public);
    let mut body = algorithm_identifier(name)?;
    body.extend_from_slice(&der(0x03, &bits));
    Ok(der(0x30, &body))
}

/// PrivateKeyInfo with the seed-only `ML-DSA-*-PrivateKey` (`[0] IMPLICIT OCTET STRING`, RFC 9881).
pub(super) fn pkcs8(name: &str, seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let mut body = der(0x02, &[0]);
    body.extend_from_slice(&algorithm_identifier(name)?);
    body.extend_from_slice(&der(0x04, &der(0x80, seed)));
    Ok(Zeroizing::new(der(0x30, &body)))
}

fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = match first {
        0..=0x7f => (first as usize, rest),
        0x81 => {
            let (&n, rest) = rest.split_first()?;
            if n < 0x80 {
                return None;
            }
            (n as usize, rest)
        }
        0x82 => {
            let [a, b, rest @ ..] = rest else { return None };
            let n = u16::from_be_bytes([*a, *b]) as usize;
            if n < 0x100 {
                return None;
            }
            (n, rest)
        }
        _ => return None,
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

pub(super) fn import_spki(name: &str, der_bytes: &[u8]) -> JsResult<Vec<u8>> {
    let info =
        p256::pkcs8::spki::SubjectPublicKeyInfoRef::from_der(der_bytes).map_err(|_| data_error("Invalid SPKI key data"))?;
    if info.algorithm.oid != oid(name)? || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {name} key")));
    }
    let key = info.subject_public_key.as_bytes().ok_or_else(|| data_error("Invalid SPKI key data"))?;
    check_public(name, key)?;
    Ok(key.to_vec())
}

/// `ML-DSA-*-PrivateKey ::= CHOICE { seed [0] OCTET STRING (SIZE (32)), expandedKey OCTET STRING,
/// both SEQUENCE { seed, expandedKey } }` (RFC 9881). Only the seed forms import: `expandedKey`
/// alone is a NotSupportedError, and `both` is accepted once its expanded key matches the seed.
pub(super) fn import_pkcs8(name: &str, der_bytes: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let info = p256::pkcs8::PrivateKeyInfoRef::from_der(der_bytes).map_err(|_| data_error("Invalid PKCS #8 key data"))?;
    if info.algorithm.oid != oid(name)? || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {name} key")));
    }
    let bad = || data_error("Invalid ML-DSA private key");
    let p = params(name)?;
    let (tag, body, rest) = element(info.private_key.as_bytes()).ok_or_else(bad)?;
    if !rest.is_empty() {
        return Err(bad());
    }
    match tag {
        0x80 if body.len() == 32 => Ok(Zeroizing::new(body.to_vec())),
        0x04 if body.len() == p.expanded => {
            Err(JsError::dom("NotSupportedError", "ML-DSA private keys in the expandedKey format are not supported"))
        }
        0x30 => {
            let (seed_tag, seed, rest) = element(body).ok_or_else(bad)?;
            let (key_tag, key, rest) = element(rest).ok_or_else(bad)?;
            if seed_tag != 0x04 || seed.len() != 32 || key_tag != 0x04 || key.len() != p.expanded || !rest.is_empty() {
                return Err(bad());
            }
            let expanded = expand_seed(p, seed)?;
            let derived = sk_encode(&expanded.rho, &expanded.k_seed, &expanded.tr, &expanded.s1, &expanded.s2, &expanded.t0, p);
            if !keccak::equal(&derived, key) {
                return Err(data_error("The ML-DSA seed does not correspond to the expanded key"));
            }
            Ok(Zeroizing::new(seed.to_vec()))
        }
        _ => Err(bad()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntt_round_trips() {
        let mut poly = [0i32; N];
        for i in 0..N {
            poly[i] = ((i * 31337 + 17) as i32) % Q;
        }
        let hat = ntt(&poly);
        assert_eq!(inv_ntt(&hat), poly);
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn neon_ntt_and_mat_vec_match_scalar() {
        let mut poly = [0i32; N];
        for i in 0..N {
            poly[i] = ((i * 123457 + 89) as i32) % Q;
        }
        let hat_scalar = ntt_scalar(&poly);
        let hat_neon = unsafe { neon::ntt(&poly) };
        assert_eq!(hat_neon, hat_scalar);
        assert_eq!(unsafe { neon::inv_ntt(&hat_neon) }, inv_ntt_scalar(&hat_scalar));

        let a_hat = expand_a(&[0x55u8; 32], 4, 4);
        let v_hat = vec![hat_neon; 4];
        let mut out_scalar = vec![[0i32; N]; 4];
        let mut out_neon = vec![[0i32; N]; 4];
        mat_vec_mul_ntt_into_scalar(&a_hat, &v_hat, &mut out_scalar);
        unsafe { neon::mat_vec_mul_ntt_into(&a_hat, &v_hat, &mut out_neon) };
        assert_eq!(out_neon, out_scalar);
    }

    #[test]
    fn keygen_sign_verify_and_der_round_trip() {
        for name in ["ML-DSA-44", "ML-DSA-65", "ML-DSA-87"] {
            let seed = random_seed().unwrap();
            let pk = public_of(name, &seed).unwrap();
            assert_eq!(pk.len(), params(name).unwrap().public);

            // Empty context
            let sig = sign(name, &seed, b"hello ML-DSA", b"").unwrap();
            assert_eq!(sig.len(), params(name).unwrap().signature);
            assert!(verify(name, &pk, &sig, b"hello ML-DSA", b"").unwrap());
            assert!(!verify(name, &pk, &sig, b"hello ML-DSA!", b"").unwrap());
            assert!(!verify(name, &pk, &sig, b"hello ML-DSA", b"ctx").unwrap());

            // Non-empty context (up to 255 bytes)
            let ctx = [0x42u8; 255];
            let sig_ctx = sign(name, &seed, b"msg", &ctx).unwrap();
            assert!(verify(name, &pk, &sig_ctx, b"msg", &ctx).unwrap());
            assert!(!verify(name, &pk, &sig_ctx, b"msg", &[]).unwrap());
            assert!(sign(name, &seed, b"msg", &[0u8; 256]).is_err());
            assert!(verify(name, &pk, &sig_ctx, b"msg", &[0u8; 256]).is_err());

            // Bit flip in signature fails verification
            let mut bad_sig = sig.clone();
            bad_sig[0] ^= 1;
            assert!(!verify(name, &pk, &bad_sig, b"hello ML-DSA", b"").unwrap());

            // SPKI / PKCS#8 round-trip
            let spki_der = spki(name, &pk).unwrap();
            assert_eq!(import_spki(name, &spki_der).unwrap(), pk);
            let pkcs8_der = pkcs8(name, &seed).unwrap();
            assert_eq!(&*import_pkcs8(name, &pkcs8_der).unwrap(), &*seed);

            // Wrong parameter set OID is rejected
            let other = if name == "ML-DSA-44" { "ML-DSA-65" } else { "ML-DSA-44" };
            assert!(import_spki(other, &spki_der).is_err());
            assert!(import_pkcs8(other, &pkcs8_der).is_err());
        }
    }

    #[test]
    fn wpt_fixture_seed_matches_public_key_and_pkcs8() {
        // ML-DSA-44 seed from WPT ML-DSA_importKey_fixtures.js
        let seed: [u8; 32] = [
            153, 21, 95, 99, 48, 150, 218, 124, 190, 8, 122, 137, 72, 184, 79, 118,
            123, 16, 249, 1, 200, 35, 194, 64, 177, 221, 43, 200, 112, 5, 201, 62,
        ];
        let pk = public_of("ML-DSA-44", &seed).unwrap();
        assert_eq!(pk.len(), 1312);
        // First 16 bytes of WPT raw-public for ML-DSA-44: 5598d544c614b154c8bc216824a1c17f
        assert_eq!(
            &pk[..16],
            &[0x55, 0x98, 0xd5, 0x44, 0xc6, 0x14, 0xb1, 0x54, 0xc8, 0xbc, 0x21, 0x68, 0x24, 0xa1, 0xc1, 0x7f]
        );
        // Last 8 bytes: 28ef031f9b44e45 -> 0x28, 0xef, 0x03, 0x1f, 0x9b, 0x44, 0xe4, 0x5 -> wait: 528ef031f9b44e45
        assert_eq!(&pk[1304..], &[0x52, 0x8e, 0xf0, 0x31, 0xf9, 0xb4, 0x4e, 0x45]);

        // PKCS#8 matches WPT mldsa_key_fixtures.js byte-for-byte
        let expected_pkcs8: [u8; 54] = [
            48, 52, 2, 1, 0, 48, 11, 6, 9, 96, 134, 72, 1, 101, 3, 4, 3, 17, 4, 34, 128,
            32, 153, 21, 95, 99, 48, 150, 218, 124, 190, 8, 122, 137, 72, 184, 79, 118,
            123, 16, 249, 1, 200, 35, 194, 64, 177, 221, 43, 200, 112, 5, 201, 62,
        ];
        assert_eq!(&*pkcs8("ML-DSA-44", &seed).unwrap(), &expected_pkcs8[..]);
    }
}
