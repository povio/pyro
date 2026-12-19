//! ML-KEM-512, ML-KEM-768 and ML-KEM-1024 (FIPS 203) for Web Crypto.
//!
//! Native constant-time FIPS 203 implementation using 8-lane NEON `int16x8_t` lazy Montgomery
//! NTT / InvNTT / BaseMul (`aarch64`) and 2×-parallel ARMv8.2-SHA3 (`keccak::SpongeX2`) for
//! matrix `A` expansion (`SampleNTT`) and centered binomial noise sampling (`SamplePolyCBD`),
//! with cached `A_hat^T` and `H(ek)` on encapsulation/decapsulation keys.
//!
//! Formats follow the Modern Algorithms spec section 6: `spki` and `pkcs8` with the
//! 2.16.840.1.101.3.4.4.{1,2,3} OIDs (RFC 9935), `raw-public`, `raw-seed`, and the AKP JWK.

use super::{data_error, keccak, operation_error};
use crypto_bigint::zeroize::{Zeroize, Zeroizing};
use p256::pkcs8::der::Decode as _;
use p256::pkcs8::ObjectIdentifier;
use pyro_js::{JsError, JsResult};

const N: usize = 256;
const Q: i32 = 3329;
const Q_I16: i16 = 3329;
/// `Q^-1 mod 2^16 = -3327` (`3329 * (-3327) ≡ 1 mod 65536`).
const Q_INV: i16 = -3327;
/// `R^2 mod Q = 2^32 mod 3329 = 1353`.
const R2_MOD_Q: i16 = 1353;
/// `128^-1 * R^2 mod Q = 3303 * 1353 mod 3329 = 1441` (cancels both `128^-1` and `R^-1` from `basemul`).
const F_INV_MONT: i16 = 1441;

type Poly = [i16; N];

/// The three parameter sets: names, OID arc, and FIPS 203 parameters.
#[derive(Clone, Copy)]
struct Set {
    name: &'static str,
    arc: u8,
    k: usize,
    eta1: usize,
    eta2: usize,
    du: usize,
    dv: usize,
    public: usize,
    ciphertext: usize,
    expanded: usize,
}

const SETS: [Set; 3] = [
    Set {
        name: "ML-KEM-512",
        arc: 1,
        k: 2,
        eta1: 3,
        eta2: 2,
        du: 10,
        dv: 4,
        public: 800,
        ciphertext: 768,
        expanded: 1632,
    },
    Set {
        name: "ML-KEM-768",
        arc: 2,
        k: 3,
        eta1: 2,
        eta2: 2,
        du: 10,
        dv: 4,
        public: 1184,
        ciphertext: 1088,
        expanded: 2400,
    },
    Set {
        name: "ML-KEM-1024",
        arc: 3,
        k: 4,
        eta1: 2,
        eta2: 2,
        du: 11,
        dv: 5,
        public: 1568,
        ciphertext: 1568,
        expanded: 3168,
    },
];

fn params(name: &str) -> JsResult<&'static Set> {
    SETS.iter()
        .find(|s| s.name == name)
        .ok_or_else(|| JsError::dom("NotSupportedError", format!("Unsupported algorithm '{name}'")))
}

pub(super) fn is_ml_kem(name: &str) -> bool {
    SETS.iter().any(|s| s.name == name)
}

// ----- FIPS 203 Modular Arithmetic & Twiddle Tables ------------------------

const fn pow_mod(mut base: u32, mut exp: u32) -> i32 {
    let mut acc = 1u32;
    while exp > 0 {
        if exp & 1 != 0 {
            acc = (acc * base) % (Q as u32);
        }
        base = (base * base) % (Q as u32);
        exp >>= 1;
    }
    acc as i32
}

const fn center_q(x: i32) -> i16 {
    let r = x % Q;
    let r = if r < 0 { r + Q } else { r };
    if r > Q / 2 { (r - Q) as i16 } else { r as i16 }
}

const fn compute_zetas_mont() -> [i16; 128] {
    let mut out = [0i16; 128];
    let mut i = 0usize;
    while i < 128 {
        let br7 = ((i as u8).reverse_bits() >> 1) as u32;
        let z = pow_mod(17, br7);
        out[i] = center_q((z * 65536) % Q);
        i += 1;
    }
    out
}

const fn compute_zetas_twist() -> [i16; 128] {
    let mut out = [0i16; 128];
    let mut i = 0usize;
    while i < 128 {
        out[i] = ZETAS_MONT[i].wrapping_mul(Q_INV);
        i += 1;
    }
    out
}

const fn compute_gammas_mont() -> [i16; 128] {
    let mut out = [0i16; 128];
    let mut i = 0usize;
    while i < 128 {
        let br7 = ((i as u8).reverse_bits() >> 1) as u32;
        let g = pow_mod(17, 2 * br7 + 1);
        out[i] = center_q((g * 65536) % Q);
        i += 1;
    }
    out
}

const fn compute_gammas_twist() -> [i16; 128] {
    let mut out = [0i16; 128];
    let mut i = 0usize;
    while i < 128 {
        out[i] = GAMMAS_MONT[i].wrapping_mul(Q_INV);
        i += 1;
    }
    out
}

const ZETAS_MONT: [i16; 128] = compute_zetas_mont();
#[cfg(target_arch = "aarch64")]
const ZETAS_TWIST: [i16; 128] = compute_zetas_twist();
const GAMMAS_MONT: [i16; 128] = compute_gammas_mont();
#[cfg(target_arch = "aarch64")]
const GAMMAS_TWIST: [i16; 128] = compute_gammas_twist();

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn mont_reduce(a: i32) -> i16 {
    let t = (a as i16).wrapping_mul(Q_INV);
    ((a - (t as i32) * Q) >> 16) as i16
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn fqmul(a: i16, b: i16) -> i16 {
    mont_reduce((a as i32) * (b as i32))
}

#[inline(always)]
fn barrett_reduce(a: i16) -> i16 {
    const V: i32 = 20159; // round(2^26 / 3329)
    let t = ((V * (a as i32) + (1 << 25)) >> 26) as i16;
    a - t * Q_I16
}

#[inline(always)]
fn csubq_pos(a: i16) -> u16 {
    let mut r = barrett_reduce(a);
    r += (r >> 15) & Q_I16;
    r as u16
}

// ----- 8-lane NEON int16x8_t NTT / InvNTT / BaseMul (aarch64) --------------

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{F_INV_MONT, GAMMAS_MONT, GAMMAS_TWIST, N, Q_I16, Q_INV, R2_MOD_Q, ZETAS_MONT, ZETAS_TWIST};
    use core::arch::aarch64::*;

    /// 8-lane Montgomery multiply `a * b * 2^-16 mod Q` using pre-twisted `b_tw = b * (-3327) mod 2^16`.
    /// 4 instructions for 8 lanes!
    #[inline(always)]
    unsafe fn fqmul_tw_x8(a: int16x8_t, b: int16x8_t, b_tw: int16x8_t, q_vec: int16x8_t) -> int16x8_t {
        unsafe {
            let hi = vqdmulhq_s16(a, b);
            let t = vmulq_s16(a, b_tw);
            let tq = vqdmulhq_s16(t, q_vec);
            vhsubq_s16(hi, tq)
        }
    }

    /// 8-lane Barrett reduction into `[-1664, 1664]` in 3 NEON instructions.
    #[inline(always)]
    unsafe fn barrett_x8(a: int16x8_t, q_vec: int16x8_t, v_vec: int16x8_t) -> int16x8_t {
        unsafe {
            let t = vqrdmulhq_s16(a, v_vec);
            let t = vrshrq_n_s16::<11>(t);
            vmlsq_s16(a, t, q_vec)
        }
    }

    #[target_feature(enable = "neon")]
    pub(super) unsafe fn ntt(r: &mut [i16; N]) {
        unsafe {
            let q_vec = vdupq_n_s16(Q_I16);
            let v_vec = vdupq_n_s16(20159);
            let mut k = 1usize;

            // Layers len = 128, 64, 32, 16, 8 (contiguous 8-lane vectors).
            let mut len = 128usize;
            while len >= 8 {
                let mut start = 0usize;
                while start < N {
                    let z = vdupq_n_s16(ZETAS_MONT[k]);
                    let z_tw = vdupq_n_s16(ZETAS_TWIST[k]);
                    k += 1;
                    let mut j = start;
                    let end = start + len;
                    while j < end {
                        let a = vld1q_s16(r.as_ptr().add(j));
                        let b = vld1q_s16(r.as_ptr().add(j + len));
                        let t = fqmul_tw_x8(b, z, z_tw, q_vec);
                        vst1q_s16(r.as_mut_ptr().add(j), vaddq_s16(a, t));
                        vst1q_s16(r.as_mut_ptr().add(j + len), vsubq_s16(a, t));
                        j += 8;
                    }
                    start += 2 * len;
                }
                len >>= 1;
            }

            // Layer len = 4: 2 groups of 4+4 per 16 elements.
            {
                let mut start = 0usize;
                while start < N {
                    let z0 = ZETAS_MONT[k];
                    let z1 = ZETAS_MONT[k + 1];
                    let tw0 = ZETAS_TWIST[k];
                    let tw1 = ZETAS_TWIST[k + 1];
                    k += 2;
                    let z = vcombine_s16(vdup_n_s16(z0), vdup_n_s16(z1));
                    let z_tw = vcombine_s16(vdup_n_s16(tw0), vdup_n_s16(tw1));
                    let v0 = vld1q_s16(r.as_ptr().add(start));
                    let v1 = vld1q_s16(r.as_ptr().add(start + 8));
                    let a = vcombine_s16(vget_low_s16(v0), vget_low_s16(v1));
                    let b = vcombine_s16(vget_high_s16(v0), vget_high_s16(v1));
                    let t = fqmul_tw_x8(b, z, z_tw, q_vec);
                    let hi = vaddq_s16(a, t);
                    let lo = vsubq_s16(a, t);
                    vst1q_s16(r.as_mut_ptr().add(start), vcombine_s16(vget_low_s16(hi), vget_low_s16(lo)));
                    vst1q_s16(r.as_mut_ptr().add(start + 8), vcombine_s16(vget_high_s16(hi), vget_high_s16(lo)));
                    start += 16;
                }
            }

            // Layer len = 2 + final Barrett reduction: 4 groups of 2+2 per 16 elements.
            {
                let mut start = 0usize;
                while start < N {
                    let z_arr = [
                        ZETAS_MONT[k], ZETAS_MONT[k],
                        ZETAS_MONT[k + 1], ZETAS_MONT[k + 1],
                        ZETAS_MONT[k + 2], ZETAS_MONT[k + 2],
                        ZETAS_MONT[k + 3], ZETAS_MONT[k + 3],
                    ];
                    let tw_arr = [
                        ZETAS_TWIST[k], ZETAS_TWIST[k],
                        ZETAS_TWIST[k + 1], ZETAS_TWIST[k + 1],
                        ZETAS_TWIST[k + 2], ZETAS_TWIST[k + 2],
                        ZETAS_TWIST[k + 3], ZETAS_TWIST[k + 3],
                    ];
                    k += 4;
                    let z = vld1q_s16(z_arr.as_ptr());
                    let z_tw = vld1q_s16(tw_arr.as_ptr());
                    let v0 = vreinterpretq_s32_s16(vld1q_s16(r.as_ptr().add(start)));
                    let v1 = vreinterpretq_s32_s16(vld1q_s16(r.as_ptr().add(start + 8)));
                    let a = vreinterpretq_s16_s32(vuzp1q_s32(v0, v1));
                    let b = vreinterpretq_s16_s32(vuzp2q_s32(v0, v1));
                    let t = fqmul_tw_x8(b, z, z_tw, q_vec);
                    let hi = vreinterpretq_s32_s16(barrett_x8(vaddq_s16(a, t), q_vec, v_vec));
                    let lo = vreinterpretq_s32_s16(barrett_x8(vsubq_s16(a, t), q_vec, v_vec));
                    vst1q_s16(r.as_mut_ptr().add(start), vreinterpretq_s16_s32(vzip1q_s32(hi, lo)));
                    vst1q_s16(r.as_mut_ptr().add(start + 8), vreinterpretq_s16_s32(vzip2q_s32(hi, lo)));
                    start += 16;
                }
            }
        }
    }

    /// Inverse NTT scaled by `128^-1 * R^2 mod Q = 1441` (cancels both `128^-1` and `R^-1` from `basemul`).
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn inv_ntt_tomont(r: &mut [i16; N]) {
        unsafe {
            let q_vec = vdupq_n_s16(Q_I16);
            let v_vec = vdupq_n_s16(20159);
            let mut k = 127usize;

            // Layer len = 2
            {
                let mut start = 0usize;
                while start < N {
                    let z_arr = [
                        ZETAS_MONT[k], ZETAS_MONT[k],
                        ZETAS_MONT[k - 1], ZETAS_MONT[k - 1],
                        ZETAS_MONT[k - 2], ZETAS_MONT[k - 2],
                        ZETAS_MONT[k - 3], ZETAS_MONT[k - 3],
                    ];
                    let tw_arr = [
                        ZETAS_TWIST[k], ZETAS_TWIST[k],
                        ZETAS_TWIST[k - 1], ZETAS_TWIST[k - 1],
                        ZETAS_TWIST[k - 2], ZETAS_TWIST[k - 2],
                        ZETAS_TWIST[k - 3], ZETAS_TWIST[k - 3],
                    ];
                    k -= 4;
                    let z = vld1q_s16(z_arr.as_ptr());
                    let z_tw = vld1q_s16(tw_arr.as_ptr());
                    let v0 = vreinterpretq_s32_s16(vld1q_s16(r.as_ptr().add(start)));
                    let v1 = vreinterpretq_s32_s16(vld1q_s16(r.as_ptr().add(start + 8)));
                    let a = vreinterpretq_s16_s32(vuzp1q_s32(v0, v1));
                    let b = vreinterpretq_s16_s32(vuzp2q_s32(v0, v1));
                    let sum = vreinterpretq_s32_s16(vaddq_s16(a, b));
                    let diff = vreinterpretq_s32_s16(fqmul_tw_x8(vsubq_s16(b, a), z, z_tw, q_vec));
                    vst1q_s16(r.as_mut_ptr().add(start), vreinterpretq_s16_s32(vzip1q_s32(sum, diff)));
                    vst1q_s16(r.as_mut_ptr().add(start + 8), vreinterpretq_s16_s32(vzip2q_s32(sum, diff)));
                    start += 16;
                }
            }

            // Layer len = 4
            {
                let mut start = 0usize;
                while start < N {
                    let z0 = ZETAS_MONT[k];
                    let z1 = ZETAS_MONT[k - 1];
                    let tw0 = ZETAS_TWIST[k];
                    let tw1 = ZETAS_TWIST[k - 1];
                    k -= 2;
                    let z = vcombine_s16(vdup_n_s16(z0), vdup_n_s16(z1));
                    let z_tw = vcombine_s16(vdup_n_s16(tw0), vdup_n_s16(tw1));
                    let v0 = vld1q_s16(r.as_ptr().add(start));
                    let v1 = vld1q_s16(r.as_ptr().add(start + 8));
                    let a = vcombine_s16(vget_low_s16(v0), vget_low_s16(v1));
                    let b = vcombine_s16(vget_high_s16(v0), vget_high_s16(v1));
                    let sum = vaddq_s16(a, b);
                    let diff = fqmul_tw_x8(vsubq_s16(b, a), z, z_tw, q_vec);
                    vst1q_s16(r.as_mut_ptr().add(start), vcombine_s16(vget_low_s16(sum), vget_low_s16(diff)));
                    vst1q_s16(r.as_mut_ptr().add(start + 8), vcombine_s16(vget_high_s16(sum), vget_high_s16(diff)));
                    start += 16;
                }
            }

            // Layers len = 8, 16, 32, 64, 128; Barrett-reduce sums at len = 8 and len = 64 to keep headroom.
            let mut len = 8usize;
            while len <= 128 {
                let mut start = 0usize;
                let reduce_sum = len == 8 || len == 64;
                while start < N {
                    let z = vdupq_n_s16(ZETAS_MONT[k]);
                    let z_tw = vdupq_n_s16(ZETAS_TWIST[k]);
                    k = k.wrapping_sub(1);
                    let mut j = start;
                    let end = start + len;
                    while j < end {
                        let a = vld1q_s16(r.as_ptr().add(j));
                        let b = vld1q_s16(r.as_ptr().add(j + len));
                        let mut sum = vaddq_s16(a, b);
                        if reduce_sum {
                            sum = barrett_x8(sum, q_vec, v_vec);
                        }
                        let diff = fqmul_tw_x8(vsubq_s16(b, a), z, z_tw, q_vec);
                        vst1q_s16(r.as_mut_ptr().add(j), sum);
                        vst1q_s16(r.as_mut_ptr().add(j + len), diff);
                        j += 8;
                    }
                    start += 2 * len;
                }
                len <<= 1;
            }

            // Final scale by F_INV_MONT = 1441 (128^-1 * R^2 mod Q).
            let f_vec = vdupq_n_s16(F_INV_MONT);
            let f_tw = vdupq_n_s16(F_INV_MONT.wrapping_mul(Q_INV));
            let mut i = 0usize;
            while i < N {
                let v = vld1q_s16(r.as_ptr().add(i));
                vst1q_s16(r.as_mut_ptr().add(i), fqmul_tw_x8(v, f_vec, f_tw, q_vec));
                i += 8;
            }
        }
    }

    /// 8-lane Montgomery reduction of two `int32x4_t` accumulators `(lo, hi)` into `int16x8_t`.
    #[inline(always)]
    unsafe fn mont_reduce_i32x8(lo: int32x4_t, hi: int32x4_t, q_vec: int16x8_t, qinv_vec: int16x8_t) -> int16x8_t {
        unsafe {
            let lo16 = vmovn_s32(lo);
            let hi16 = vmovn_s32(hi);
            let a_lo = vcombine_s16(lo16, hi16);
            let t = vmulq_s16(a_lo, qinv_vec);
            let tq_lo = vmull_s16(vget_low_s16(t), vget_low_s16(q_vec));
            let tq_hi = vmull_high_s16(t, q_vec);
            let r_lo = vshrn_n_s32::<16>(vsubq_s32(lo, tq_lo));
            let r_hi = vshrn_n_s32::<16>(vsubq_s32(hi, tq_hi));
            vcombine_s16(r_lo, r_hi)
        }
    }

    /// Vectorized dot-product in NTT domain: `out = sum_{j=0..k} a[j] * b[j]` (scaled by `R^-1`).
    /// Accumulates all `k` terms in 32-bit NEON lanes before a single Montgomery reduction!
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn polyvec_basemul_acc(a: &[[i16; N]], b: &[[i16; N]], out: &mut [i16; N]) {
        unsafe {
            let q_vec = vdupq_n_s16(Q_I16);
            let qinv_vec = vdupq_n_s16(Q_INV);
            let mut i = 0usize;
            while i < N {
                let g = vld1q_s16(GAMMAS_MONT.as_ptr().add(i / 2));
                let g_tw = vld1q_s16(GAMMAS_TWIST.as_ptr().add(i / 2));
                let mut acc0_lo = vdupq_n_s32(0);
                let mut acc0_hi = vdupq_n_s32(0);
                let mut acc1_lo = vdupq_n_s32(0);
                let mut acc1_hi = vdupq_n_s32(0);
                for j in 0..a.len() {
                    let av0 = vld1q_s16(a[j].as_ptr().add(i));
                    let av1 = vld1q_s16(a[j].as_ptr().add(i + 8));
                    let bv0 = vld1q_s16(b[j].as_ptr().add(i));
                    let bv1 = vld1q_s16(b[j].as_ptr().add(i + 8));
                    let a0 = vuzp1q_s16(av0, av1);
                    let a1 = vuzp2q_s16(av0, av1);
                    let b0 = vuzp1q_s16(bv0, bv1);
                    let b1 = vuzp2q_s16(bv0, bv1);

                    // b1_g = b1 * gamma_mont * R^-1 = b1 * gamma (in [-Q, Q])
                    let b1_g = fqmul_tw_x8(b1, g, g_tw, q_vec);
                    acc0_lo = vmlal_s16(acc0_lo, vget_low_s16(a0), vget_low_s16(b0));
                    acc0_hi = vmlal_high_s16(acc0_hi, a0, b0);
                    acc0_lo = vmlal_s16(acc0_lo, vget_low_s16(a1), vget_low_s16(b1_g));
                    acc0_hi = vmlal_high_s16(acc0_hi, a1, b1_g);

                    acc1_lo = vmlal_s16(acc1_lo, vget_low_s16(a0), vget_low_s16(b1));
                    acc1_hi = vmlal_high_s16(acc1_hi, a0, b1);
                    acc1_lo = vmlal_s16(acc1_lo, vget_low_s16(a1), vget_low_s16(b0));
                    acc1_hi = vmlal_high_s16(acc1_hi, a1, b0);
                }
                let c0 = mont_reduce_i32x8(acc0_lo, acc0_hi, q_vec, qinv_vec);
                let c1 = mont_reduce_i32x8(acc1_lo, acc1_hi, q_vec, qinv_vec);
                vst1q_s16(out.as_mut_ptr().add(i), vzip1q_s16(c0, c1));
                vst1q_s16(out.as_mut_ptr().add(i + 8), vzip2q_s16(c0, c1));
                i += 16;
            }
        }
    }

    /// Convert `poly` from `R^-1`-scaled to normal domain (`* R^2 mod Q`), add `e`, and canonicalize.
    #[target_feature(enable = "neon")]
    pub(super) unsafe fn poly_tomont_add(a: &mut [i16; N], e: &[i16; N]) {
        unsafe {
            let q_vec = vdupq_n_s16(Q_I16);
            let v_vec = vdupq_n_s16(20159);
            let r2 = vdupq_n_s16(R2_MOD_Q);
            let r2_tw = vdupq_n_s16(R2_MOD_Q.wrapping_mul(Q_INV));
            let mut i = 0usize;
            while i < N {
                let va = vld1q_s16(a.as_ptr().add(i));
                let ve = vld1q_s16(e.as_ptr().add(i));
                let scaled = fqmul_tw_x8(va, r2, r2_tw, q_vec);
                let sum = barrett_x8(vaddq_s16(scaled, ve), q_vec, v_vec);
                vst1q_s16(a.as_mut_ptr().add(i), sum);
                i += 8;
            }
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn ntt_scalar(r: &mut Poly) {
    let mut k = 1usize;
    let mut len = 128usize;
    while len >= 2 {
        let mut start = 0usize;
        while start < N {
            let zeta = ZETAS_MONT[k];
            k += 1;
            for j in start..(start + len) {
                let t = fqmul(zeta, r[j + len]);
                r[j + len] = r[j] - t;
                r[j] = r[j] + t;
            }
            start += 2 * len;
        }
        len >>= 1;
    }
    for c in r.iter_mut() {
        *c = barrett_reduce(*c);
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn inv_ntt_tomont_scalar(r: &mut Poly) {
    let mut k = 127usize;
    let mut len = 2usize;
    while len <= 128 {
        let mut start = 0usize;
        while start < N {
            let zeta = ZETAS_MONT[k];
            k = k.wrapping_sub(1);
            for j in start..(start + len) {
                let t = r[j];
                r[j] = barrett_reduce(t + r[j + len]);
                r[j + len] = fqmul(zeta, r[j + len] - t);
            }
            start += 2 * len;
        }
        len <<= 1;
    }
    for c in r.iter_mut() {
        *c = fqmul(*c, F_INV_MONT);
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn polyvec_basemul_acc_scalar(a: &[Poly], b: &[Poly], out: &mut Poly) {
    for i in 0..128 {
        let g = GAMMAS_MONT[i];
        let mut acc0 = 0i32;
        let mut acc1 = 0i32;
        for j in 0..a.len() {
            let a0 = a[j][2 * i] as i32;
            let a1 = a[j][2 * i + 1] as i32;
            let b0 = b[j][2 * i] as i32;
            let b1 = b[j][2 * i + 1] as i32;
            let b1_g = fqmul(b1 as i16, g) as i32;
            acc0 += a0 * b0 + a1 * b1_g;
            acc1 += a0 * b1 + a1 * b0;
        }
        out[2 * i] = mont_reduce(acc0);
        out[2 * i + 1] = mont_reduce(acc1);
    }
}

#[inline]
fn ntt(r: &mut Poly) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        neon::ntt(r);
    }
    #[cfg(not(target_arch = "aarch64"))]
    ntt_scalar(r);
}

#[inline]
fn inv_ntt_tomont(r: &mut Poly) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        neon::inv_ntt_tomont(r);
    }
    #[cfg(not(target_arch = "aarch64"))]
    inv_ntt_tomont_scalar(r);
}

#[inline]
fn polyvec_basemul_acc(a: &[Poly], b: &[Poly], out: &mut Poly) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        neon::polyvec_basemul_acc(a, b, out);
    }
    #[cfg(not(target_arch = "aarch64"))]
    polyvec_basemul_acc_scalar(a, b, out);
}

#[inline]
fn poly_tomont_add(a: &mut Poly, e: &Poly) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        neon::poly_tomont_add(a, e);
    }
    #[cfg(not(target_arch = "aarch64"))]
    for i in 0..N {
        a[i] = barrett_reduce(fqmul(a[i], R2_MOD_Q) + e[i]);
    }
}

// ----- FIPS 203 Sampling (SpongeX2 ARMv8.2-SHA3) ---------------------------

fn sample_ntt_from_buf(buf: &[u8], out: &mut Poly, count: &mut usize) {
    let mut pos = 0usize;
    while *count < N && pos + 3 <= buf.len() {
        let d1 = (buf[pos] as u16) | (((buf[pos + 1] & 0x0f) as u16) << 8);
        let d2 = ((buf[pos + 1] >> 4) as u16) | ((buf[pos + 2] as u16) << 4);
        pos += 3;
        if d1 < Q as u16 {
            out[*count] = d1 as i16;
            *count += 1;
        }
        if *count < N && d2 < Q as u16 {
            out[*count] = d2 as i16;
            *count += 1;
        }
    }
}

fn sample_ntt_x2(rho: &[u8; 32], idx0: [u8; 2], idx1: [u8; 2]) -> (Poly, Poly) {
    let mut sx2 = keccak::SpongeX2::shake128();
    sx2.absorb_same(rho);
    sx2.absorb_pair(&idx0, &idx1);
    sx2.finish_shake();
    let mut p0 = [0i16; N];
    let mut p1 = [0i16; N];
    let mut c0 = 0usize;
    let mut c1 = 0usize;
    let mut b0 = [0u8; 168];
    let mut b1 = [0u8; 168];
    while c0 < N || c1 < N {
        sx2.squeeze_block(&mut b0, &mut b1);
        if c0 < N {
            sample_ntt_from_buf(&b0, &mut p0, &mut c0);
        }
        if c1 < N {
            sample_ntt_from_buf(&b1, &mut p1, &mut c1);
        }
    }
    (p0, p1)
}

fn sample_ntt_x1(rho: &[u8; 32], idx: [u8; 2]) -> Poly {
    let mut s = keccak::Sponge::shake128();
    s.absorb(rho);
    s.absorb(&idx);
    s.finish_shake();
    let mut p = [0i16; N];
    let mut c = 0usize;
    let mut buf = [0u8; 168];
    while c < N {
        s.squeeze(&mut buf);
        sample_ntt_from_buf(&buf, &mut p, &mut c);
    }
    p
}

/// Generate `A_hat` (`transposed = false`: `XOF(rho, j, i)`) or `A_hat^T` (`transposed = true`: `XOF(rho, i, j)`),
/// sampling 2 polynomials in parallel with ARMv8.2-SHA3 `SpongeX2`.
fn expand_matrix(rho: &[u8; 32], k: usize, transposed: bool) -> Vec<Vec<Poly>> {
    let mut coords = Vec::with_capacity(k * k);
    for i in 0..k {
        for j in 0..k {
            let pair = if transposed { [i as u8, j as u8] } else { [j as u8, i as u8] };
            coords.push((i, j, pair));
        }
    }
    let mut mat = vec![vec![[0i16; N]; k]; k];
    let mut idx = 0usize;
    while idx + 1 < coords.len() {
        let (i0, j0, c0) = coords[idx];
        let (i1, j1, c1) = coords[idx + 1];
        let (p0, p1) = sample_ntt_x2(rho, c0, c1);
        mat[i0][j0] = p0;
        mat[i1][j1] = p1;
        idx += 2;
    }
    if idx < coords.len() {
        let (i0, j0, c0) = coords[idx];
        mat[i0][j0] = sample_ntt_x1(rho, c0);
    }
    mat
}

fn cbd2(buf: &[u8]) -> Poly {
    let mut out = [0i16; N];
    for i in 0..32 {
        let t = u32::from_le_bytes(buf[4 * i..4 * i + 4].try_into().expect("4 bytes"));
        let d = (t & 0x5555_5555) + ((t >> 1) & 0x5555_5555);
        for j in 0..8 {
            let a = ((d >> (4 * j)) & 0x3) as i16;
            let b = ((d >> (4 * j + 2)) & 0x3) as i16;
            out[8 * i + j] = a - b;
        }
    }
    out
}

fn cbd3(buf: &[u8]) -> Poly {
    let mut out = [0i16; N];
    for i in 0..64 {
        let t = (buf[3 * i] as u32) | ((buf[3 * i + 1] as u32) << 8) | ((buf[3 * i + 2] as u32) << 16);
        let d = (t & 0x0024_9249) + ((t >> 1) & 0x0024_9249) + ((t >> 2) & 0x0024_9249);
        for j in 0..4 {
            let a = ((d >> (6 * j)) & 0x7) as i16;
            let b = ((d >> (6 * j + 3)) & 0x7) as i16;
            out[4 * i + j] = a - b;
        }
    }
    out
}

fn sample_cbd_x2(sigma: &[u8; 32], n0: u8, n1: u8, eta: usize) -> (Poly, Poly) {
    let mut sx2 = keccak::SpongeX2::shake256();
    sx2.absorb_same(sigma);
    sx2.absorb_pair(&[n0], &[n1]);
    sx2.finish_shake();
    if eta == 3 {
        let mut b0 = [0u8; 192];
        let mut b1 = [0u8; 192];
        sx2.squeeze(&mut b0, &mut b1);
        (cbd3(&b0), cbd3(&b1))
    } else {
        let mut b0 = [0u8; 128];
        let mut b1 = [0u8; 128];
        sx2.squeeze(&mut b0, &mut b1);
        (cbd2(&b0), cbd2(&b1))
    }
}

fn sample_cbd_x1(sigma: &[u8; 32], n: u8, eta: usize) -> Poly {
    let mut s = keccak::Sponge::shake256();
    s.absorb(sigma);
    s.absorb(&[n]);
    s.finish_shake();
    if eta == 3 {
        let mut buf = [0u8; 192];
        s.squeeze(&mut buf);
        cbd3(&buf)
    } else {
        let mut buf = [0u8; 128];
        s.squeeze(&mut buf);
        cbd2(&buf)
    }
}

// ----- FIPS 203 Compression & ByteEncode / ByteDecode ----------------------

/// Exact constant-time `Compress_d(x) = round((2^d / 3329) * x) mod 2^d` for `x in [0, 3328]`, `d <= 11`.
#[inline(always)]
fn compress_d(x: u16, d: u32) -> u32 {
    let num = ((x as u64) << d) + 1664;
    let q = (num.wrapping_mul(20_642_679) >> 36) as u32;
    q & ((1u32 << d) - 1)
}

#[inline(always)]
fn decompress_d(y: u32, d: u32) -> i16 {
    ((y * (Q as u32) + (1u32 << (d - 1))) >> d) as i16
}

fn poly_to_bytes_12(poly: &Poly, out: &mut [u8]) {
    for i in 0..128 {
        let t0 = csubq_pos(poly[2 * i]);
        let t1 = csubq_pos(poly[2 * i + 1]);
        out[3 * i] = t0 as u8;
        out[3 * i + 1] = ((t0 >> 8) | (t1 << 4)) as u8;
        out[3 * i + 2] = (t1 >> 4) as u8;
    }
}

/// FIPS 203 7.2 checked 12-bit decode: fails if any coefficient `>= Q`.
fn poly_from_bytes_12_checked(bytes: &[u8]) -> Option<Poly> {
    let mut out = [0i16; N];
    for i in 0..128 {
        let t0 = (bytes[3 * i] as u16) | (((bytes[3 * i + 1] & 0x0f) as u16) << 8);
        let t1 = ((bytes[3 * i + 1] >> 4) as u16) | ((bytes[3 * i + 2] as u16) << 4);
        if t0 >= Q as u16 || t1 >= Q as u16 {
            return None;
        }
        out[2 * i] = t0 as i16;
        out[2 * i + 1] = t1 as i16;
    }
    Some(out)
}

fn poly_compress_into(poly: &Poly, d: usize, out: &mut [u8]) {
    match d {
        4 => {
            for i in 0..128 {
                let c0 = compress_d(csubq_pos(poly[2 * i]), 4) as u8;
                let c1 = compress_d(csubq_pos(poly[2 * i + 1]), 4) as u8;
                out[i] = c0 | (c1 << 4);
            }
        }
        5 => {
            for i in 0..32 {
                let mut t = [0u8; 8];
                for j in 0..8 {
                    t[j] = compress_d(csubq_pos(poly[8 * i + j]), 5) as u8;
                }
                let o = &mut out[5 * i..5 * i + 5];
                o[0] = t[0] | (t[1] << 5);
                o[1] = (t[1] >> 3) | (t[2] << 2) | (t[3] << 7);
                o[2] = (t[3] >> 1) | (t[4] << 4);
                o[3] = (t[4] >> 4) | (t[5] << 1) | (t[6] << 6);
                o[4] = (t[6] >> 2) | (t[7] << 3);
            }
        }
        10 => {
            for i in 0..64 {
                let c0 = compress_d(csubq_pos(poly[4 * i]), 10);
                let c1 = compress_d(csubq_pos(poly[4 * i + 1]), 10);
                let c2 = compress_d(csubq_pos(poly[4 * i + 2]), 10);
                let c3 = compress_d(csubq_pos(poly[4 * i + 3]), 10);
                let o = &mut out[5 * i..5 * i + 5];
                o[0] = c0 as u8;
                o[1] = ((c0 >> 8) | (c1 << 2)) as u8;
                o[2] = ((c1 >> 6) | (c2 << 4)) as u8;
                o[3] = ((c2 >> 4) | (c3 << 6)) as u8;
                o[4] = (c3 >> 2) as u8;
            }
        }
        11 => {
            for i in 0..32 {
                let mut t = [0u32; 8];
                for j in 0..8 {
                    t[j] = compress_d(csubq_pos(poly[8 * i + j]), 11);
                }
                let o = &mut out[11 * i..11 * i + 11];
                o[0] = t[0] as u8;
                o[1] = ((t[0] >> 8) | (t[1] << 3)) as u8;
                o[2] = ((t[1] >> 5) | (t[2] << 6)) as u8;
                o[3] = (t[2] >> 2) as u8;
                o[4] = ((t[2] >> 10) | (t[3] << 1)) as u8;
                o[5] = ((t[3] >> 7) | (t[4] << 4)) as u8;
                o[6] = ((t[4] >> 4) | (t[5] << 7)) as u8;
                o[7] = (t[5] >> 1) as u8;
                o[8] = ((t[5] >> 9) | (t[6] << 2)) as u8;
                o[9] = ((t[6] >> 6) | (t[7] << 5)) as u8;
                o[10] = (t[7] >> 3) as u8;
            }
        }
        _ => unreachable!(),
    }
}

fn poly_decompress(bytes: &[u8], d: usize) -> Poly {
    let mut out = [0i16; N];
    match d {
        4 => {
            for i in 0..128 {
                let b = bytes[i] as u32;
                out[2 * i] = decompress_d(b & 0x0f, 4);
                out[2 * i + 1] = decompress_d(b >> 4, 4);
            }
        }
        5 => {
            for i in 0..32 {
                let b = &bytes[5 * i..5 * i + 5];
                let t = [
                    (b[0] & 0x1f) as u32,
                    ((b[0] >> 5) | ((b[1] & 0x03) << 3)) as u32,
                    ((b[1] >> 2) & 0x1f) as u32,
                    ((b[1] >> 7) | ((b[2] & 0x0f) << 1)) as u32,
                    ((b[2] >> 4) | ((b[3] & 0x01) << 4)) as u32,
                    ((b[3] >> 1) & 0x1f) as u32,
                    ((b[3] >> 6) | ((b[4] & 0x07) << 2)) as u32,
                    (b[4] >> 3) as u32,
                ];
                for j in 0..8 {
                    out[8 * i + j] = decompress_d(t[j], 5);
                }
            }
        }
        10 => {
            for i in 0..64 {
                let b = &bytes[5 * i..5 * i + 5];
                let c0 = (b[0] as u32) | (((b[1] & 0x03) as u32) << 8);
                let c1 = ((b[1] >> 2) as u32) | (((b[2] & 0x0f) as u32) << 6);
                let c2 = ((b[2] >> 4) as u32) | (((b[3] & 0x3f) as u32) << 4);
                let c3 = ((b[3] >> 6) as u32) | ((b[4] as u32) << 2);
                out[4 * i] = decompress_d(c0, 10);
                out[4 * i + 1] = decompress_d(c1, 10);
                out[4 * i + 2] = decompress_d(c2, 10);
                out[4 * i + 3] = decompress_d(c3, 10);
            }
        }
        11 => {
            for i in 0..32 {
                let b = &bytes[11 * i..11 * i + 11];
                let t = [
                    (b[0] as u32) | (((b[1] & 0x07) as u32) << 8),
                    ((b[1] >> 3) as u32) | (((b[2] & 0x3f) as u32) << 5),
                    ((b[2] >> 6) as u32) | ((b[3] as u32) << 2) | (((b[4] & 0x01) as u32) << 10),
                    ((b[4] >> 1) as u32) | (((b[5] & 0x0f) as u32) << 7),
                    ((b[5] >> 4) as u32) | (((b[6] & 0x7f) as u32) << 4),
                    ((b[6] >> 7) as u32) | ((b[7] as u32) << 1) | (((b[8] & 0x03) as u32) << 9),
                    ((b[8] >> 2) as u32) | (((b[9] & 0x1f) as u32) << 6),
                    ((b[9] >> 5) as u32) | ((b[10] as u32) << 3),
                ];
                for j in 0..8 {
                    out[8 * i + j] = decompress_d(t[j], 11);
                }
            }
        }
        _ => unreachable!(),
    }
    out
}

fn poly_from_msg(m: &[u8; 32]) -> Poly {
    let mut out = [0i16; N];
    for i in 0..32 {
        let byte = m[i];
        for j in 0..8 {
            let bit = ((byte >> j) & 1) as i16;
            out[8 * i + j] = -bit & ((Q_I16 + 1) / 2);
        }
    }
    out
}

fn poly_to_msg(poly: &Poly) -> [u8; 32] {
    let mut out = [0u8; 32];
    for i in 0..32 {
        let mut byte = 0u8;
        for j in 0..8 {
            let b = compress_d(csubq_pos(poly[8 * i + j]), 1) as u8;
            byte |= b << j;
        }
        out[i] = byte;
    }
    out
}

// ----- FIPS 203 Hash Helpers -----------------------------------------------

fn sha3_256_arr(data: &[u8]) -> [u8; 32] {
    let mut s = keccak::Sponge::sha3_256();
    s.absorb(data);
    s.finish_sha3();
    let mut out = [0u8; 32];
    s.squeeze(&mut out);
    out
}

fn sha3_512_pair(a: &[u8], b: &[u8]) -> ([u8; 32], [u8; 32]) {
    let mut s = keccak::Sponge::sha3_512();
    s.absorb(a);
    s.absorb(b);
    s.finish_sha3();
    let mut buf = [0u8; 64];
    s.squeeze(&mut buf);
    let mut first = [0u8; 32];
    let mut second = [0u8; 32];
    first.copy_from_slice(&buf[..32]);
    second.copy_from_slice(&buf[32..]);
    buf.zeroize();
    (first, second)
}

fn shake256_pair_32(a: &[u8], b: &[u8]) -> [u8; 32] {
    let mut s = keccak::Sponge::shake256();
    s.absorb(a);
    s.absorb(b);
    s.finish_shake();
    let mut out = [0u8; 32];
    s.squeeze(&mut out);
    out
}

// ----- FIPS 203 Core KeyGen / Encaps / Decaps ------------------------------

pub(super) struct CachedEncapsKey {
    set: &'static Set,
    ek_bytes: Vec<u8>,
    ek_hash: [u8; 32],
    t_hat: Vec<Poly>,
    a_hat_t: Vec<Vec<Poly>>,
}

pub(super) struct CachedDecapsKey {
    encaps: CachedEncapsKey,
    s_hat: Vec<Poly>,
    z: [u8; 32],
}

impl Drop for CachedDecapsKey {
    fn drop(&mut self) {
        for p in &mut self.s_hat {
            p.zeroize();
        }
        self.z.zeroize();
    }
}

/// Shared keygen helper returning `(ek_bytes, s_hat, t_hat, a_hat, z)`.
fn keygen_core(set: &'static Set, seed: &[u8]) -> JsResult<(Vec<u8>, Vec<Poly>, Vec<Poly>, Vec<Vec<Poly>>, [u8; 32])> {
    if seed.len() != 64 {
        return Err(data_error("An ML-KEM seed must be 64 bytes"));
    }
    let k = set.k;
    let d = &seed[..32];
    let z: [u8; 32] = seed[32..64].try_into().expect("32 bytes");
    let (rho, mut sigma) = sha3_512_pair(d, &[k as u8]);

    let a_hat = expand_matrix(&rho, k, false);

    // Sample 2*k noise polynomials (s[0..k], e[0..k]) in pairs via SpongeX2.
    let mut se = vec![[0i16; N]; 2 * k];
    for pair in 0..k {
        let (p0, p1) = sample_cbd_x2(&sigma, (2 * pair) as u8, (2 * pair + 1) as u8, set.eta1);
        se[2 * pair] = p0;
        se[2 * pair + 1] = p1;
    }
    sigma.zeroize();
    let mut e_hat = se.split_off(k);
    let mut s_hat = se;
    for p in &mut s_hat {
        ntt(p);
    }
    for p in &mut e_hat {
        ntt(p);
    }

    let mut t_hat = vec![[0i16; N]; k];
    let mut ek_bytes = vec![0u8; set.public];
    for i in 0..k {
        polyvec_basemul_acc(&a_hat[i], &s_hat, &mut t_hat[i]);
        poly_tomont_add(&mut t_hat[i], &e_hat[i]);
        poly_to_bytes_12(&t_hat[i], &mut ek_bytes[i * 384..(i + 1) * 384]);
    }
    ek_bytes[k * 384..].copy_from_slice(&rho);
    for p in &mut e_hat {
        p.zeroize();
    }
    Ok((ek_bytes, s_hat, t_hat, a_hat, z))
}

/// K-PKE.Encrypt using pre-expanded `a_hat_t` and `t_hat`.
fn pke_encrypt_into(key: &CachedEncapsKey, m: &[u8; 32], r: &[u8; 32], ct_out: &mut [u8]) {
    let set = key.set;
    let k = set.k;

    // Sample y[0..k] (eta1), e1[0..k] (eta2), e2 (eta2).
    let mut y = [[0i16; N]; 4];
    let mut e1 = [[0i16; N]; 4];
    let mut nonce = 0u8;
    // Sample y in pairs
    let mut i = 0usize;
    while i + 1 < k {
        let (p0, p1) = sample_cbd_x2(r, nonce, nonce + 1, set.eta1);
        y[i] = p0;
        y[i + 1] = p1;
        nonce += 2;
        i += 2;
    }
    if i < k {
        y[i] = sample_cbd_x1(r, nonce, set.eta1);
        nonce += 1;
    }
    // Sample e1[0..k] + e2 (total k + 1 polynomials, all eta2 = 2) in pairs!
    let mut e_all = [[0i16; N]; 5];
    let total_e = k + 1;
    let mut j = 0usize;
    while j + 1 < total_e {
        let (p0, p1) = sample_cbd_x2(r, nonce, nonce + 1, set.eta2);
        e_all[j] = p0;
        e_all[j + 1] = p1;
        nonce += 2;
        j += 2;
    }
    if j < total_e {
        e_all[j] = sample_cbd_x1(r, nonce, set.eta2);
    }
    e1[..k].copy_from_slice(&e_all[..k]);
    let e2 = e_all[k];

    for p in &mut y[..k] {
        ntt(p);
    }

    let u_poly_bytes = 32 * set.du;
    let mut u_poly = [0i16; N];
    for i in 0..k {
        polyvec_basemul_acc(&key.a_hat_t[i], &y[..k], &mut u_poly);
        inv_ntt_tomont(&mut u_poly);
        for idx in 0..N {
            u_poly[idx] += e1[i][idx];
        }
        poly_compress_into(&u_poly, set.du, &mut ct_out[i * u_poly_bytes..(i + 1) * u_poly_bytes]);
    }

    let mut v_poly = [0i16; N];
    polyvec_basemul_acc(&key.t_hat, &y[..k], &mut v_poly);
    inv_ntt_tomont(&mut v_poly);
    let mu = poly_from_msg(m);
    for idx in 0..N {
        v_poly[idx] += e2[idx] + mu[idx];
    }
    poly_compress_into(&v_poly, set.dv, &mut ct_out[k * u_poly_bytes..]);
}

/// A fresh random seed `d || z`.
pub(super) fn random_seed() -> JsResult<Zeroizing<Vec<u8>>> {
    let mut seed = Zeroizing::new(vec![0u8; 64]);
    getrandom::fill(&mut seed).map_err(|e| operation_error(e.to_string()))?;
    Ok(seed)
}

/// ML-KEM.KeyGen_internal(d, z) (FIPS 203 6.1): the encapsulation key of a seed.
pub(super) fn public_of(name: &str, seed: &[u8]) -> JsResult<Vec<u8>> {
    let set = params(name)?;
    let (ek_bytes, mut s_hat, _, _, mut z) = keygen_core(set, seed)?;
    for p in &mut s_hat {
        p.zeroize();
    }
    z.zeroize();
    Ok(ek_bytes)
}

/// The encapsulation key check of FIPS 203 7.2 (length, and every coefficient reduced).
pub(super) fn check_public(name: &str, public: &[u8]) -> JsResult<()> {
    let set = params(name)?;
    if public.len() != set.public {
        return Err(data_error("Invalid ML-KEM public key length"));
    }
    for i in 0..set.k {
        if poly_from_bytes_12_checked(&public[i * 384..(i + 1) * 384]).is_none() {
            return Err(data_error("Invalid ML-KEM public key"));
        }
    }
    Ok(())
}

pub(super) fn parse_encaps(name: &str, public: &[u8]) -> JsResult<CachedEncapsKey> {
    let set = params(name)?;
    if public.len() != set.public {
        return Err(operation_error("Invalid ML-KEM public key length"));
    }
    let mut t_hat = Vec::with_capacity(set.k);
    for i in 0..set.k {
        let poly = poly_from_bytes_12_checked(&public[i * 384..(i + 1) * 384])
            .ok_or_else(|| operation_error("Invalid ML-KEM public key"))?;
        t_hat.push(poly);
    }
    let rho: [u8; 32] = public[set.k * 384..].try_into().expect("32 bytes");
    let a_hat_t = expand_matrix(&rho, set.k, true);
    let ek_hash = sha3_256_arr(public);
    Ok(CachedEncapsKey { set, ek_bytes: public.to_vec(), ek_hash, t_hat, a_hat_t })
}

fn encapsulate_with_cached(key: &CachedEncapsKey, m: &[u8; 32]) -> (Zeroizing<Vec<u8>>, Vec<u8>) {
    let (k_shared, mut r) = sha3_512_pair(m, &key.ek_hash);
    let mut ct = vec![0u8; key.set.ciphertext];
    pke_encrypt_into(key, m, &r, &mut ct);
    r.zeroize();
    (Zeroizing::new(k_shared.to_vec()), ct)
}

pub(super) fn encapsulate_cached(key: &CachedEncapsKey) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    let mut m = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *m).map_err(|e| operation_error(e.to_string()))?;
    Ok(encapsulate_with_cached(key, &m))
}

#[cfg(test)]
pub(super) fn encapsulate(name: &str, public: &[u8]) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    let mut m = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *m).map_err(|e| operation_error(e.to_string()))?;
    encapsulate_with(name, public, &m)
}

#[cfg(test)]
pub(super) fn encapsulate_with(name: &str, public: &[u8], m: &[u8; 32]) -> JsResult<(Zeroizing<Vec<u8>>, Vec<u8>)> {
    let key = parse_encaps(name, public)?;
    Ok(encapsulate_with_cached(&key, m))
}

pub(super) fn expand_decaps(name: &str, seed: &[u8]) -> JsResult<CachedDecapsKey> {
    let set = params(name)?;
    let (ek_bytes, s_hat, t_hat, a_hat, z) = keygen_core(set, seed)?;
    let k = set.k;
    // Transpose A_hat in memory (zero extra SHAKE128 calls!).
    let mut a_hat_t = vec![vec![[0i16; N]; k]; k];
    for i in 0..k {
        for j in 0..k {
            a_hat_t[j][i] = a_hat[i][j];
        }
    }
    let ek_hash = sha3_256_arr(&ek_bytes);
    let encaps = CachedEncapsKey { set, ek_bytes, ek_hash, t_hat, a_hat_t };
    Ok(CachedDecapsKey { encaps, s_hat, z })
}

pub(super) fn decapsulate_cached(key: &CachedDecapsKey, ciphertext: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let set = key.encaps.set;
    if ciphertext.len() != set.ciphertext {
        return Err(operation_error("Invalid ML-KEM ciphertext length"));
    }
    let k = set.k;
    let u_poly_bytes = 32 * set.du;

    let mut u = [[0i16; N]; 4];
    for i in 0..k {
        u[i] = poly_decompress(&ciphertext[i * u_poly_bytes..(i + 1) * u_poly_bytes], set.du);
        ntt(&mut u[i]);
    }
    let v = poly_decompress(&ciphertext[k * u_poly_bytes..], set.dv);

    let mut su = [0i16; N];
    polyvec_basemul_acc(&key.s_hat, &u[..k], &mut su);
    inv_ntt_tomont(&mut su);
    let mut w = [0i16; N];
    for i in 0..N {
        w[i] = v[i] - su[i];
    }
    let mut m_prime = poly_to_msg(&w);

    let (mut k_prime, mut r_prime) = sha3_512_pair(&m_prime, &key.encaps.ek_hash);
    let mut k_bar = shake256_pair_32(&key.z, ciphertext);
    let mut c_prime = [0u8; 1568];
    let c_prime_slice = &mut c_prime[..set.ciphertext];
    pke_encrypt_into(&key.encaps, &m_prime, &r_prime, c_prime_slice);

    // Constant-time comparison & select (FIPS 203 Algorithm 18 implicit rejection).
    let mut diff = 0u8;
    for (&a, &b) in ciphertext.iter().zip(c_prime_slice.iter()) {
        diff |= a ^ b;
    }
    // `mask = 0xff` when `diff == 0`, `0x00` otherwise.
    let mask = ((diff as u16).wrapping_sub(1) >> 8) as u8;
    let mut out = Zeroizing::new(vec![0u8; 32]);
    for i in 0..32 {
        out[i] = (k_prime[i] & mask) | (k_bar[i] & !mask);
    }
    m_prime.zeroize();
    k_prime.zeroize();
    r_prime.zeroize();
    k_bar.zeroize();
    Ok(out)
}

#[cfg(test)]
pub(super) fn decapsulate(name: &str, seed: &[u8], ciphertext: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let dk = expand_decaps(name, seed)?;
    decapsulate_cached(&dk, ciphertext)
}

// ----- DER -----------------------------------------------------------------

fn oid(name: &str) -> JsResult<ObjectIdentifier> {
    let text = format!("2.16.840.1.101.3.4.4.{}", params(name)?.arc);
    ObjectIdentifier::new(&text).map_err(|_| data_error("Invalid algorithm identifier"))
}

/// One DER element with a definite length.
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

/// The AlgorithmIdentifier SEQUENCE of a parameter set: its OID, no parameters.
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

/// PrivateKeyInfo with the seed-only `ML-KEM-*-PrivateKey` (`[0] IMPLICIT OCTET STRING`, RFC 9935).
pub(super) fn pkcs8(name: &str, seed: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let mut body = der(0x02, &[0]);
    body.extend_from_slice(&algorithm_identifier(name)?);
    body.extend_from_slice(&der(0x04, &der(0x80, seed)));
    Ok(Zeroizing::new(der(0x30, &body)))
}

/// One DER element at the front of `input`: `(tag, content, rest)`. Definite lengths of up to two
/// bytes in their shortest form only (DER); anything else is a parse failure.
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

pub(super) fn import_spki(name: &str, der: &[u8]) -> JsResult<Vec<u8>> {
    let info =
        p256::pkcs8::spki::SubjectPublicKeyInfoRef::from_der(der).map_err(|_| data_error("Invalid SPKI key data"))?;
    if info.algorithm.oid != oid(name)? || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {name} key")));
    }
    let key = info.subject_public_key.as_bytes().ok_or_else(|| data_error("Invalid SPKI key data"))?;
    check_public(name, key)?;
    Ok(key.to_vec())
}

/// `ML-KEM-*-PrivateKey ::= CHOICE { seed [0] OCTET STRING (SIZE (64)), expandedKey OCTET STRING,
/// both SEQUENCE { seed, expandedKey } }`.
pub(super) fn import_pkcs8(name: &str, der_bytes: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    let info = p256::pkcs8::PrivateKeyInfoRef::from_der(der_bytes).map_err(|_| data_error("Invalid PKCS #8 key data"))?;
    if info.algorithm.oid != oid(name)? || info.algorithm.parameters.is_some() {
        return Err(data_error(format!("The key is not an {name} key")));
    }
    let bad = || data_error("Invalid ML-KEM private key");
    let expanded = params(name)?.expanded;
    let (tag, body, rest) = element(info.private_key.as_bytes()).ok_or_else(bad)?;
    if !rest.is_empty() {
        return Err(bad());
    }
    match tag {
        0x80 if body.len() == 64 => Ok(Zeroizing::new(body.to_vec())),
        0x04 if body.len() == expanded => {
            Err(JsError::dom("NotSupportedError", "ML-KEM private keys in the expandedKey format are not supported"))
        }
        0x30 => {
            let (seed_tag, seed, rest) = element(body).ok_or_else(bad)?;
            let (key_tag, key, rest) = element(rest).ok_or_else(bad)?;
            if seed_tag != 0x04 || seed.len() != 64 || key_tag != 0x04 || key.len() != expanded || !rest.is_empty() {
                return Err(bad());
            }
            if !expanded_matches(name, seed, key)? {
                return Err(data_error("The ML-KEM seed does not correspond to the expanded key"));
            }
            Ok(Zeroizing::new(seed.to_vec()))
        }
        _ => Err(bad()),
    }
}

/// Whether `expanded` is the FIPS 203 decapsulation key `seed` expands to (every byte compared).
fn expanded_matches(name: &str, seed: &[u8], expanded: &[u8]) -> JsResult<bool> {
    let dk = expand_decaps(name, seed)?;
    let set = dk.encaps.set;
    let mut derived = Zeroizing::new(vec![0u8; set.expanded]);
    let s_len = set.k * 384;
    for i in 0..set.k {
        poly_to_bytes_12(&dk.s_hat[i], &mut derived[i * 384..(i + 1) * 384]);
    }
    let ek_end = s_len + set.public;
    derived[s_len..ek_end].copy_from_slice(&dk.encaps.ek_bytes);
    derived[ek_end..ek_end + 32].copy_from_slice(&dk.encaps.ek_hash);
    derived[ek_end + 32..].copy_from_slice(&dk.z);
    Ok(derived.len() == expanded.len() && derived.iter().zip(expanded).fold(0u8, |all, (a, b)| all | (a ^ b)) == 0)
}

/// The seed of a `raw-seed` import.
pub(super) fn import_seed(bytes: &[u8]) -> JsResult<Zeroizing<Vec<u8>>> {
    if bytes.len() != 64 {
        return Err(data_error("An ML-KEM seed must be 64 bytes"));
    }
    Ok(Zeroizing::new(bytes.to_vec()))
}

/// SHA3-256 and SHAKE256 of the sibling keccak.rs: the hybrid KEMs' KDF and PRG.
pub(super) fn sha3_256(data: &[u8]) -> JsResult<Vec<u8>> {
    Ok(sha3_256_arr(data).to_vec())
}

pub(super) fn shake256(data: &[u8], length: usize) -> JsResult<Vec<u8>> {
    let mut s = keccak::Sponge::shake256();
    s.absorb(data);
    s.finish_shake();
    let mut out = vec![0u8; length];
    s.squeeze(&mut out);
    Ok(out)
}

#[cfg(test)]
#[allow(deprecated)]
mod tests {
    use super::*;
    use ml_kem::{Decapsulate, DecapsulationKey, EncapsulationKey, KeyExport, B32};

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    macro_rules! with_ref_set {
        ($name:expr, $P:ident, $body:block) => {
            match $name {
                "ML-KEM-512" => {
                    type $P = ml_kem::MlKem512;
                    $body
                }
                "ML-KEM-768" => {
                    type $P = ml_kem::MlKem768;
                    $body
                }
                "ML-KEM-1024" => {
                    type $P = ml_kem::MlKem1024;
                    $body
                }
                other => panic!("unexpected {other}"),
            }
        };
    }

    #[test]
    fn differential_matches_ml_kem_crate() {
        for set in &SETS {
            for trial in 0u8..5 {
                let mut seed = [0u8; 64];
                let mut m = [0u8; 32];
                for (i, b) in seed.iter_mut().enumerate() {
                    *b = trial.wrapping_mul(37).wrapping_add(i as u8);
                }
                for (i, b) in m.iter_mut().enumerate() {
                    *b = trial.wrapping_mul(53).wrapping_add(i as u8).wrapping_add(7);
                }
                let our_ek = public_of(set.name, &seed).unwrap();
                let (our_ss, our_ct) = encapsulate_with(set.name, &our_ek, &m).unwrap();
                let our_dec = decapsulate(set.name, &seed, &our_ct).unwrap();
                assert_eq!(*our_dec, *our_ss);

                let mut bad_ct = our_ct.clone();
                bad_ct[trial as usize] ^= 0x80;
                let our_rej = decapsulate(set.name, &seed, &bad_ct).unwrap();

                with_ref_set!(set.name, P, {
                    let ref_seed = ml_kem::Seed::try_from(seed.as_slice()).unwrap();
                    let ref_dk = DecapsulationKey::<P>::from_seed(ref_seed);
                    let ref_ek_bytes = ref_dk.encapsulation_key().to_bytes().to_vec();
                    assert_eq!(our_ek, ref_ek_bytes, "{} ek mismatch trial {trial}", set.name);

                    let ek_arr = ml_kem::Key::<EncapsulationKey<P>>::try_from(ref_ek_bytes.as_slice()).unwrap();
                    let ref_ek = EncapsulationKey::<P>::new(&ek_arr).unwrap();
                    let (ref_ct, ref_ss) = ref_ek.encapsulate_deterministic(&B32::from(m));
                    assert_eq!(our_ct, ref_ct.to_vec(), "{} ct mismatch trial {trial}", set.name);
                    assert_eq!(*our_ss, ref_ss.to_vec(), "{} ss mismatch trial {trial}", set.name);

                    let ref_bad_ct = ml_kem::Ciphertext::<P>::try_from(bad_ct.as_slice()).unwrap();
                    let ref_rej = ref_dk.decapsulate(&ref_bad_ct).to_vec();
                    assert_eq!(*our_rej, ref_rej, "{} implicit rejection mismatch trial {trial}", set.name);
                });
            }
        }
    }

    #[test]
    fn round_trips_in_every_set() {
        for set in &SETS {
            let seed = random_seed().unwrap();
            let public = public_of(set.name, &seed).unwrap();
            assert_eq!(public.len(), set.public);
            check_public(set.name, &public).unwrap();
            let (shared, ciphertext) = encapsulate(set.name, &public).unwrap();
            assert_eq!(ciphertext.len(), set.ciphertext);
            assert_eq!(*decapsulate(set.name, &seed, &ciphertext).unwrap(), *shared);
            let mut other = ciphertext.clone();
            other[0] ^= 1;
            assert_ne!(*decapsulate(set.name, &seed, &other).unwrap(), *shared);
            assert!(decapsulate(set.name, &seed, &ciphertext[1..]).is_err());
        }
    }

    #[test]
    fn der_round_trips_and_rejects_other_forms() {
        for set in &SETS {
            let seed = vec![7u8; 64];
            let public = public_of(set.name, &seed).unwrap();
            assert_eq!(import_spki(set.name, &spki(set.name, &public).unwrap()).unwrap(), public);
            assert_eq!(*import_pkcs8(set.name, &pkcs8(set.name, &seed).unwrap()).unwrap(), seed);
            let other = SETS.iter().find(|s| s.name != set.name).unwrap().name;
            assert!(import_spki(other, &spki(set.name, &public).unwrap()).is_err());
            assert!(import_pkcs8(other, &pkcs8(set.name, &seed).unwrap()).is_err());
            let mut bad = public.clone();
            bad[0] = 0xff;
            bad[1] |= 0x0f;
            assert!(check_public(set.name, &bad).is_err());
            assert!(check_public(set.name, &public[1..]).is_err());
            use ml_kem::ExpandedKeyEncoding as _;
            let expanded = with_ref_set!(set.name, P, {
                DecapsulationKey::<P>::from_seed(ml_kem::Seed::try_from(seed.as_slice()).unwrap())
                    .to_expanded_bytes()
                    .to_vec()
            });
            let mut both = der(0x04, &seed);
            both.extend_from_slice(&der(0x04, &expanded));
            let both_der = |body: &[u8]| {
                let mut info = der(0x02, &[0]);
                info.extend_from_slice(&algorithm_identifier(set.name).unwrap());
                info.extend_from_slice(&der(0x04, &der(0x30, body)));
                der(0x30, &info)
            };
            assert_eq!(*import_pkcs8(set.name, &both_der(&both)).unwrap(), seed);
            let mut wrong = both.clone();
            *wrong.last_mut().unwrap() ^= 1;
            assert!(import_pkcs8(set.name, &both_der(&wrong)).is_err());
            let mut only = der(0x02, &[0]);
            only.extend_from_slice(&algorithm_identifier(set.name).unwrap());
            only.extend_from_slice(&der(0x04, &der(0x04, &expanded)));
            assert!(import_pkcs8(set.name, &der(0x30, &only)).is_err());
        }
    }

    #[test]
    fn malformed_pkcs8_is_rejected() {
        let name = "ML-KEM-768";
        let seed = vec![5u8; 64];
        let good = pkcs8(name, &seed).unwrap().to_vec();
        assert!(import_pkcs8(name, &good).is_ok());
        for cut in [0, 1, 2, 10, 20, good.len() - 1] {
            assert!(import_pkcs8(name, &good[..cut]).is_err(), "truncated at {cut}");
        }
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(import_pkcs8(name, &trailing).is_err());
        let mut oversize = good.clone();
        oversize[1] = 0x81;
        oversize.insert(2, 0xff);
        assert!(import_pkcs8(name, &oversize).is_err());
        let info = |private: &[u8]| {
            let mut body = der(0x02, &[0]);
            body.extend_from_slice(&algorithm_identifier(name).unwrap());
            body.extend_from_slice(&der(0x04, private));
            der(0x30, &body)
        };
        let mut long_form = vec![0x80, 0x81, 64];
        long_form.extend_from_slice(&seed);
        assert!(import_pkcs8(name, &info(&long_form)).is_err());
        assert!(import_pkcs8(name, &info(&der(0x80, &seed[..63]))).is_err());
        let mut extra = der(0x80, &seed);
        extra.push(0);
        assert!(import_pkcs8(name, &info(&extra)).is_err());
        assert!(import_pkcs8(name, &info(&der(0x81, &seed))).is_err());
        assert!(import_pkcs8(name, &info(&der(0x80, &seed))).is_ok());
    }

    #[test]
    fn a_wrong_ciphertext_decapsulates_to_the_implicit_rejection_key() {
        for set in &SETS {
            let seed = random_seed().unwrap();
            let public = public_of(set.name, &seed).unwrap();
            let (shared, mut ciphertext) = encapsulate(set.name, &public).unwrap();
            ciphertext[3] ^= 0x40;
            let first = decapsulate(set.name, &seed, &ciphertext).unwrap();
            assert_ne!(*first, *shared);
            assert_eq!(*first, *decapsulate(set.name, &seed, &ciphertext).unwrap());
        }
    }

    #[test]
    fn matches_nist_acvp_vectors() {
        for (name, d, z, ek, dk) in super::super::mlkem_vectors::KEYGEN {
            let seed = [hex(d), hex(z)].concat();
            assert_eq!(public_of(name, &seed).unwrap(), hex(ek), "{name} key generation");
            assert!(expanded_matches(name, &seed, &hex(dk)).unwrap(), "{name} expanded decapsulation key");
            assert!(!expanded_matches(name, &[0u8; 64], &hex(dk)).unwrap());
        }
        for (name, ek, m, c, k) in super::super::mlkem_vectors::ENCAPS {
            let m: [u8; 32] = hex(m).try_into().unwrap();
            let (shared, ciphertext) = encapsulate_with(name, &hex(ek), &m).unwrap();
            assert_eq!(ciphertext, hex(c), "{name} ciphertext");
            assert_eq!(*shared, hex(k), "{name} shared key");
        }
    }
}
