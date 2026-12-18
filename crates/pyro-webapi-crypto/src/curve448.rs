//! Curve448 field arithmetic, X448 (RFC 7748) and Ed448 (RFC 8032) for Web Crypto.
//!
//! Field elements are represented in radix 2^56 (`[u64; 8]`) modulo
//! p = 2^448 - 2^224 - 1 (the Goldilocks prime).

use super::{data_error, keccak::Sponge, operation_error};
use pyro_js::JsResult;
use std::sync::OnceLock;

const MASK56: u64 = (1u64 << 56) - 1;

/// Ed448 basepoint B = (Bx, By) (RFC 8032 Section 5.2).
const ED448_BX: Fe = Fe([
    0x26a82bc70cc05e,
    0x80e18b00938e26,
    0xf72ab66511433b,
    0xa3d3a46412ae1a,
    0x0f1767ea6de324,
    0x36da9e14657047,
    0xed221d15a622bf,
    0x4f1970c66bed0d,
]);

const ED448_BY: Fe = Fe([
    0x08795bf230fa14,
    0x132c4ed7c8ad98,
    0x1ce67c39c4fdbd,
    0x05a0c2d73ad3ff,
    0xa3984087789c1e,
    0xc7624bea73736c,
    0x248876203756c9,
    0x693f46716eb6bc,
]);

/// Ed448 subgroup order L = 2^446 - 0x8335dc163bb124b65129c96fde933d8d723a70aadc873d6d54a7bb0d
/// in little-endian (57 bytes).
const ED448_L_LE: [u8; 57] = [
    0xf3, 0x44, 0x58, 0xab, 0x92, 0xc2, 0x78, 0x23, 0x55, 0x8f, 0xc5, 0x8d, 0x72, 0xc2, 0x6c, 0x21,
    0x90, 0x36, 0xd6, 0xae, 0x49, 0xdb, 0x4e, 0xc4, 0xe9, 0x23, 0xca, 0x7c, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x3f, 0x00,
];

#[derive(Clone, Copy)]
struct Fe([u64; 8]);

impl Fe {
    const ZERO: Fe = Fe([0; 8]);
    const ONE: Fe = Fe([1, 0, 0, 0, 0, 0, 0, 0]);

    fn ct_select(a: Self, b: Self, choice: u8) -> Self {
        let mask = 0u64.wrapping_sub((choice & 1) as u64);
        let mut out = [0u64; 8];
        for i in 0..8 {
            out[i] = a.0[i] ^ (mask & (a.0[i] ^ b.0[i]));
        }
        Fe(out)
    }

    fn ct_swap(a: &mut Self, b: &mut Self, choice: u8) {
        let mask = 0u64.wrapping_sub((choice & 1) as u64);
        for i in 0..8 {
            let diff = mask & (a.0[i] ^ b.0[i]);
            a.0[i] ^= diff;
            b.0[i] ^= diff;
        }
    }

    fn from_bytes(bytes: &[u8; 56]) -> Fe {
        let mut limbs = [0u64; 8];
        for i in 0..8 {
            let mut v = 0u64;
            for j in 0..7 {
                v |= (bytes[i * 7 + j] as u64) << (8 * j);
            }
            limbs[i] = v;
        }
        Fe(limbs)
    }

    fn to_bytes(self) -> [u8; 56] {
        let c = self.canonical();
        let mut out = [0u8; 56];
        for i in 0..8 {
            let v = c.0[i];
            for j in 0..7 {
                out[i * 7 + j] = (v >> (8 * j)) as u8;
            }
        }
        out
    }

    /// Reduce a value with limbs < 2^56 into canonical range [0, p).
    fn canonical(self) -> Fe {
        // Compute t = self + (2^224 + 1). If t >= 2^448, result is t - 2^448 = self - p.
        let mut t = [0u64; 8];
        let mut carry = 1u64;
        for i in 0..8 {
            let add = if i == 4 { 1u64 } else { 0u64 };
            let v = self.0[i] + add + carry;
            t[i] = v & MASK56;
            carry = v >> 56;
        }
        Fe::ct_select(self, Fe(t), carry as u8)
    }

    fn is_zero(&self) -> bool {
        let c = self.canonical();
        c.0.iter().fold(0u64, |acc, &x| acc | x) == 0
    }

    fn eq(&self, other: &Self) -> bool {
        let a = self.canonical();
        let b = other.canonical();
        let mut diff = 0u64;
        for i in 0..8 {
            diff |= a.0[i] ^ b.0[i];
        }
        diff == 0
    }

    #[inline(always)]
    fn add(&self, rhs: &Self) -> Fe {
        let mut out = [0u64; 8];
        let mut carry = 0u64;
        for i in 0..8 {
            let v = self.0[i] + rhs.0[i] + carry;
            out[i] = v & MASK56;
            carry = v >> 56;
        }
        // Carry out of bit 448 is at most 1: fold directly into limbs 0 and 4.
        let v0 = out[0] + carry;
        out[0] = v0 & MASK56;
        let mut c = v0 >> 56;
        for i in 1..4 {
            let v = out[i] + c;
            out[i] = v & MASK56;
            c = v >> 56;
        }
        let v4 = out[4] + carry + c;
        out[4] = v4 & MASK56;
        let mut c = v4 >> 56;
        for i in 5..8 {
            let v = out[i] + c;
            out[i] = v & MASK56;
            c = v >> 56;
        }
        // Final wrap carry `c` (at most 1) can only happen if limbs 4..7 were all MASK56, leaving them 0.
        out[0] += c;
        out[4] += c;
        Fe(out)
    }

    #[inline(always)]
    fn sub(&self, rhs: &Self) -> Fe {
        // Compute (2p + self - rhs) in unsigned u64 using bias 2^56 per limb:
        // TWO_P[i] <= 2^57 - 1, rhs[i] < 2^56, so `TWO_P[i] + self[i] - rhs[i]` is always >= 0!
        // Specifically: TWO_P[i] = 2^56 - 1 (except i=0: 2^56-2, i=4: 2^56-3, i=7: 2^57-1).
        // Add 2*p = (2^448 - 2^224 - 1)*2 = 2^449 - 2^225 - 2:
        // Use borrow-free unsigned subtraction with 4*p:
        // 4*p limbs: [4*2^56 - 4, 4*2^56 - 4 ...]. Even simpler: use 2*p with standard borrow in u64!
        // Since self < 2^448 and rhs < 2^448, `2p + self - rhs` is in `[0, 3p)`.
        // At each limb i, `TWO_P[i] + self[i] + carry - rhs[i]`:
        // Check minimum value: for i=0, TWO_P[0]=MASK56-1, rhs[0]<=MASK56, min = -1.
        // So add `2^56` and subtract 1 from next limb's TWO_P (i.e. bias):
        // Biased TWO_P + 2^56 - 1:
        // limb 0: 2^56 + (2^56 - 2) = 2*2^56 - 2, borrow=1 -> limb 1 gets -1
        // limb 1..3: 2^56 + (2^56 - 1) - 1 = 2*2^56 - 2
        // limb 4: 2^56 + (2^56 - 3) - 1 = 2*2^56 - 4
        // limb 5..6: 2^56 + (2^56 - 1) - 1 = 2*2^56 - 2
        // limb 7: (2*2^56 - 1) - 1 = 2*2^56 - 2 (no extra +2^56 needed since 2*2^56 - 2 >= 2^56 - 1)
        const BIASED: [u64; 8] = [
            2 * (1u64 << 56) - 2,
            2 * (1u64 << 56) - 2,
            2 * (1u64 << 56) - 2,
            2 * (1u64 << 56) - 2,
            2 * (1u64 << 56) - 4,
            2 * (1u64 << 56) - 2,
            2 * (1u64 << 56) - 2,
            2 * (1u64 << 56) - 2,
        ];
        let mut out = [0u64; 8];
        let mut carry = 0u64;
        for i in 0..8 {
            let v = BIASED[i] + self.0[i] + carry - rhs.0[i];
            out[i] = v & MASK56;
            carry = v >> 56;
        }
        // carry is in [0, 3]. Fold into limbs 0 and 4.
        let v0 = out[0] + carry;
        out[0] = v0 & MASK56;
        let mut c = v0 >> 56;
        for i in 1..4 {
            let v = out[i] + c;
            out[i] = v & MASK56;
            c = v >> 56;
        }
        let v4 = out[4] + carry + c;
        out[4] = v4 & MASK56;
        let mut c = v4 >> 56;
        for i in 5..8 {
            let v = out[i] + c;
            out[i] = v & MASK56;
            c = v >> 56;
        }
        out[0] += c;
        out[4] += c;
        Fe(out)
    }

    #[inline(always)]
    fn neg(&self) -> Fe {
        Fe::ZERO.sub(self)
    }

    #[inline(always)]
    fn reduce_limbs(mut c: [u128; 8]) -> Fe {
        // Single-pass carry propagation + Goldilocks fold (carry <= ~2^66, so at most 2 short folds).
        let mut out = [0u64; 8];
        let mut carry = 0u128;
        for i in 0..8 {
            let v = c[i] + carry;
            out[i] = (v as u64) & MASK56;
            carry = v >> 56;
        }
        // Carry <= 2^68 fits in 2 limbs; fold `carry * (2^224 + 1)` into limbs 0..1 and 4..5.
        let c_lo = (carry as u64) & MASK56;
        let c_hi = (carry >> 56) as u64;
        let v0 = out[0] + c_lo;
        out[0] = v0 & MASK56;
        let v1 = out[1] + c_hi + (v0 >> 56);
        out[1] = v1 & MASK56;
        let v2 = out[2] + (v1 >> 56);
        out[2] = v2 & MASK56;
        let v3 = out[3] + (v2 >> 56);
        out[3] = v3 & MASK56;
        let v4 = out[4] + c_lo + (v3 >> 56);
        out[4] = v4 & MASK56;
        let v5 = out[5] + c_hi + (v4 >> 56);
        out[5] = v5 & MASK56;
        let v6 = out[6] + (v5 >> 56);
        out[6] = v6 & MASK56;
        let v7 = out[7] + (v6 >> 56);
        out[7] = v7 & MASK56;
        let wrap = v7 >> 56;
        if wrap != 0 {
            let mut k = wrap;
            for i in 0..4 {
                let v = out[i] + k;
                out[i] = v & MASK56;
                k = v >> 56;
            }
            k += wrap;
            for i in 4..8 {
                let v = out[i] + k;
                out[i] = v & MASK56;
                k = v >> 56;
            }
            out[0] += k;
            out[4] += k;
        }
        let _ = &mut c;
        Fe(out)
    }

    /// Goldilocks Karatsuba multiplication modulo p = 2^448 - 2^224 - 1 (48 muls instead of 64).
    /// Writing a = a0 + phi*a1 and b = b0 + phi*b1 where phi = 2^224 (phi^2 = phi + 1):
    /// a * b = (a0*b0 + a1*b1) + phi * ((a0 + a1)*(b0 + b1) - a0*b0)
    ///       = lo + hi + phi * (mid - lo)  where mid = (a0+a1)*(b0+b1), lo = a0*b0, hi = a1*b1.
    /// Wait: (a0 + phi*a1)(b0 + phi*b1) = a0*b0 + phi*(a0*b1 + a1*b0) + (phi+1)*a1*b1
    ///       = (a0*b0 + a1*b1) + phi*((a0+a1)(b0+b1) - a0*b0).
    /// Using 3 4x4 products (16 muls each = 48 muls total).
    #[inline]
    fn mul(&self, rhs: &Self) -> Fe {
        let a = &self.0;
        let b = &rhs.0;
        let a0 = [a[0] as u128, a[1] as u128, a[2] as u128, a[3] as u128];
        let a1 = [a[4] as u128, a[5] as u128, a[6] as u128, a[7] as u128];
        let b0 = [b[0] as u128, b[1] as u128, b[2] as u128, b[3] as u128];
        let b1 = [b[4] as u128, b[5] as u128, b[6] as u128, b[7] as u128];
        let as_ = [a0[0] + a1[0], a0[1] + a1[1], a0[2] + a1[2], a0[3] + a1[3]];
        let bs = [b0[0] + b1[0], b0[1] + b1[1], b0[2] + b1[2], b0[3] + b1[3]];

        // 4x4 products (7 limbs each: indices 0..7)
        let mut lo = [0u128; 7];
        let mut hi = [0u128; 7];
        let mut mid = [0u128; 7];
        for i in 0..4 {
            for j in 0..4 {
                lo[i + j] += a0[i] * b0[j];
                hi[i + j] += a1[i] * b1[j];
                mid[i + j] += as_[i] * bs[j];
            }
        }
        // Result in phi-basis: R = (lo + hi) + phi * (mid - lo)
        // Note: mid[k] >= lo[k] + hi[k] >= lo[k] ALWAYS because a, b >= 0!
        // Fold upper limbs (k = 4..7, representing phi * 2^(56*(k-4))):
        // For L = lo + hi: L[k] (k>=4) adds to limb k-4 of phi-part (i.e. limb k of 8-limb result).
        // For H = mid - lo: H[k] (k>=4) represents phi^2 * 2^(56*(k-4)) = (phi + 1) * 2^(56*(k-4)),
        // so it adds to BOTH limb k-4 AND limb k of the 8-limb result!
        let mut c = [0u128; 8];
        for k in 0..4 {
            c[k] = lo[k] + hi[k];
            c[k + 4] = mid[k] - lo[k];
        }
        for k in 4..7 {
            let l_up = lo[k] + hi[k];
            let h_up = mid[k] - lo[k];
            c[k] += l_up + h_up;
            c[k - 4] += h_up;
        }
        Self::reduce_limbs(c)
    }

    #[inline]
    fn mul_small(&self, s: u64) -> Fe {
        let mut c = [0u128; 8];
        let s = s as u128;
        for i in 0..8 {
            c[i] = (self.0[i] as u128) * s;
        }
        Self::reduce_limbs(c)
    }

    /// Goldilocks Karatsuba squaring modulo p = 2^448 - 2^224 - 1 (30 muls instead of 36).
    #[inline]
    fn sq(&self) -> Fe {
        let a = &self.0;
        let a0 = [a[0] as u128, a[1] as u128, a[2] as u128, a[3] as u128];
        let a1 = [a[4] as u128, a[5] as u128, a[6] as u128, a[7] as u128];
        let as_ = [a0[0] + a1[0], a0[1] + a1[1], a0[2] + a1[2], a0[3] + a1[3]];

        let mut lo = [0u128; 7];
        let mut hi = [0u128; 7];
        let mut mid = [0u128; 7];
        for i in 0..4 {
            lo[2 * i] += a0[i] * a0[i];
            hi[2 * i] += a1[i] * a1[i];
            mid[2 * i] += as_[i] * as_[i];
            let a0_2 = a0[i] << 1;
            let a1_2 = a1[i] << 1;
            let as_2 = as_[i] << 1;
            for j in (i + 1)..4 {
                lo[i + j] += a0_2 * a0[j];
                hi[i + j] += a1_2 * a1[j];
                mid[i + j] += as_2 * as_[j];
            }
        }
        let mut c = [0u128; 8];
        for k in 0..4 {
            c[k] = lo[k] + hi[k];
            c[k + 4] = mid[k] - lo[k];
        }
        for k in 4..7 {
            let l_up = lo[k] + hi[k];
            let h_up = mid[k] - lo[k];
            c[k] += l_up + h_up;
            c[k - 4] += h_up;
        }
        Self::reduce_limbs(c)
    }

    /// Compute self^(2^n) by n squarings.
    fn sqn(&self, n: usize) -> Fe {
        let mut r = *self;
        for _ in 0..n {
            r = r.sq();
        }
        r
    }

    /// Compute self^(2^224 - 1) and self^(2^222 - 1) helpers for inversion and sqrt.
    fn pow_222_m1(&self) -> (Fe, Fe) {
        // Compute x^(2^k - 1) chain up to 222 and 223/224.
        let x2 = self.sq().mul(self); // 2^2 - 1
        let x3 = x2.sq().mul(self); // 2^3 - 1
        let x6 = x3.sqn(3).mul(&x3); // 2^6 - 1
        let x12 = x6.sqn(6).mul(&x6); // 2^12 - 1
        let x13 = x12.sq().mul(self); // 2^13 - 1
        let x26 = x13.sqn(13).mul(&x13); // 2^26 - 1
        let x27 = x26.sq().mul(self); // 2^27 - 1
        let x54 = x27.sqn(27).mul(&x27); // 2^54 - 1
        let x55 = x54.sq().mul(self); // 2^55 - 1
        let x110 = x55.sqn(55).mul(&x55); // 2^110 - 1
        let x111 = x110.sq().mul(self); // 2^111 - 1
        let x222 = x111.sqn(111).mul(&x111); // 2^222 - 1
        (x222, x222.sq().mul(self)) // (2^222 - 1, 2^223 - 1)
    }

    /// Modular inverse self^(p - 2) mod p.
    /// p - 2 = 2^448 - 2^224 - 3 = (2^223 - 1) * 2^225 + (2^224 - 3).
    fn inv(&self) -> Fe {
        let (x222, x223) = self.pow_222_m1();
        x223.sqn(223).mul(&x222).sqn(2).mul(self)
    }

    /// Combined `sqrt(u / v)` via RFC 8032 Section 5.2.3 single-exponentiation formula:
    /// `x = u^3 * v * (u^5 * v^3)^((p - 3) / 4)` where `(p - 3) / 4 = 2^446 - 2^222 - 1`.
    /// Saves a full 448-bit inversion (~450 squarings) compared to `(u * v.inv()).sqrt()`.
    fn sqrt_ratio(u: &Fe, v: &Fe) -> Fe {
        let u2 = u.sq();
        let u3 = u2.mul(u);
        let u5 = u3.mul(&u2);
        let v3 = v.sq().mul(v);
        let base = u5.mul(&v3);
        // (p - 3) / 4 = (2^223 - 1) * 2^223 + (2^222 - 1) - wait:
        // (2^448 - 2^224 - 1 - 3) / 4 = 2^446 - 2^222 - 1
        // = (2^224 - 1) * 2^222 - 1 = (2^224 - 2) * 2^222 + (2^222 - 1)
        // = (2^223 - 1) * 2^223 + (2^222 - 1)
        // Verify: (2^223 - 1) * 2^223 + 2^222 - 1 = 2^446 - 2^223 + 2^222 - 1 = 2^446 - 2^222 - 1. Exact!
        let (x222, x223) = base.pow_222_m1();
        let pow = x223.sqn(223).mul(&x222);
        u3.mul(v).mul(&pow)
    }
}

// ----- X448 (RFC 7748 Section 5) ------------------------------------------

fn clamp_x448(k: &[u8; 56]) -> [u8; 56] {
    let mut s = *k;
    s[0] &= 252;
    s[55] |= 128;
    s
}

/// RFC 7748 X448 scalar multiplication.
pub(super) fn x448(k: &[u8; 56], u: &[u8; 56]) -> [u8; 56] {
    let k = clamp_x448(k);
    let x_1 = Fe::from_bytes(u);
    let mut x_2 = Fe::ONE;
    let mut z_2 = Fe::ZERO;
    let mut x_3 = x_1;
    let mut z_3 = Fe::ONE;
    let mut swap = 0u8;

    for t in (0..448).rev() {
        let k_t = (k[t / 8] >> (t % 8)) & 1;
        swap ^= k_t;
        Fe::ct_swap(&mut x_2, &mut x_3, swap);
        Fe::ct_swap(&mut z_2, &mut z_3, swap);
        swap = k_t;

        let a = x_2.add(&z_2);
        let aa = a.sq();
        let b = x_2.sub(&z_2);
        let bb = b.sq();
        let e = aa.sub(&bb);
        let c = x_3.add(&z_3);
        let d = x_3.sub(&z_3);
        let da = d.mul(&a);
        let cb = c.mul(&b);
        x_3 = da.add(&cb).sq();
        z_3 = x_1.mul(&da.sub(&cb).sq());
        x_2 = aa.mul(&bb);
        z_2 = e.mul(&aa.add(&e.mul_small(39081)));
    }

    Fe::ct_swap(&mut x_2, &mut x_3, swap);
    Fe::ct_swap(&mut z_2, &mut z_3, swap);

    x_2.mul(&z_2.inv()).to_bytes()
}

pub(super) fn x448_public_of(private: &[u8]) -> JsResult<Vec<u8>> {
    let secret: [u8; 56] = private.try_into().map_err(|_| data_error("Invalid X448 private key"))?;
    let clamped = clamp_x448(&secret);
    let mut scalar = [0u8; 57];
    scalar[..56].copy_from_slice(&clamped);
    // Use a precomputed Ed448-isogenous basepoint table for u = 5 and map back via u = y^2 / x^2.
    static X448_TABLE: OnceLock<Box<[[AffinePoint; 8]; 114]>> = OnceLock::new();
    let table = X448_TABLE.get_or_init(|| {
        // Find Ed448 point P0 with 2-isogeny image u = y^2 / x^2 = 5:
        // d*5*x^4 - 6*x^2 + 1 = 0 => x^2 = (6 - sqrt(36 - 20*d)) / (10*d) (the quadratic residue root).
        let u = Fe([5, 0, 0, 0, 0, 0, 0, 0]);
        let disc = Fe([36 + 20 * 39081, 0, 0, 0, 0, 0, 0, 0]); // 36 - 20*(-39081) = 781656
        let sqrt_disc = Fe::sqrt_ratio(&disc, &Fe::ONE);
        let num = Fe([6, 0, 0, 0, 0, 0, 0, 0]).sub(&sqrt_disc);
        let den = Fe([10 * 39081, 0, 0, 0, 0, 0, 0, 0]).neg();
        let x2 = num.mul(&den.inv());
        let x = Fe::sqrt_ratio(&x2, &Fe::ONE);
        let y = Fe::sqrt_ratio(&u.mul(&x2), &Fe::ONE);
        build_affine_base_table(Point { x, y, z: Fe::ONE })
    });
    let pt = Point::base_scalar_mul_table_ct(&scalar, table);
    let u = pt.y.sq().mul(&pt.x.sq().inv());
    Ok(u.to_bytes().to_vec())
}

pub(super) fn x448_derive(private: &[u8], public: &[u8]) -> JsResult<Vec<u8>> {
    let secret: [u8; 56] = private.try_into().map_err(|_| data_error("Invalid X448 private key"))?;
    let peer: [u8; 56] = public.try_into().map_err(|_| data_error("Invalid X448 public key"))?;
    let shared = x448(&secret, &peer);
    if shared.iter().fold(0u8, |acc, &b| acc | b) == 0 {
        return Err(operation_error("The X448 shared secret is all zeros"));
    }
    Ok(shared.to_vec())
}

// ----- Ed448 (RFC 8032 Section 5.2) ---------------------------------------

#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
}

#[derive(Clone, Copy)]
struct AffinePoint {
    x: Fe,
    y: Fe,
}

impl AffinePoint {
    const IDENTITY: AffinePoint = AffinePoint { x: Fe::ZERO, y: Fe::ONE };

    #[inline(always)]
    fn ct_select(a: Self, b: Self, choice: u8) -> Self {
        Self { x: Fe::ct_select(a.x, b.x, choice), y: Fe::ct_select(a.y, b.y, choice) }
    }
}

/// Batch-convert 114x8 projective multiples of `base` to affine using Montgomery's trick (1 inversion total).
fn build_affine_base_table(mut base: Point) -> Box<[[AffinePoint; 8]; 114]> {
    let mut proj = vec![[Point::IDENTITY; 8]; 114];
    for row in &mut proj {
        row[0] = base;
        for j in 1..8 {
            row[j] = if (j + 1) % 2 == 0 { row[(j + 1) / 2 - 1].double() } else { row[j - 1].add(&base) };
        }
        base = row[7].double(); // 16 * base
    }

    const TOTAL: usize = 114 * 8;
    let mut prefix = vec![Fe::ONE; TOTAL];
    let mut acc = Fe::ONE;
    for i in 0..TOTAL {
        let p = &proj[i / 8][i % 8];
        acc = acc.mul(&p.z);
        prefix[i] = acc;
    }
    let mut inv_acc = acc.inv();
    let mut out = Box::new([[AffinePoint::IDENTITY; 8]; 114]);
    for i in (0..TOTAL).rev() {
        let p = &proj[i / 8][i % 8];
        let z_inv = if i > 0 { inv_acc.mul(&prefix[i - 1]) } else { inv_acc };
        inv_acc = inv_acc.mul(&p.z);
        out[i / 8][i % 8] = AffinePoint { x: p.x.mul(&z_inv), y: p.y.mul(&z_inv) };
    }
    out
}

impl Point {
    const IDENTITY: Point = Point { x: Fe::ZERO, y: Fe::ONE, z: Fe::ONE };
    const BASE: Point = Point { x: ED448_BX, y: ED448_BY, z: Fe::ONE };

    fn is_identity(&self) -> bool {
        self.x.is_zero() && self.y.eq(&self.z) && !self.z.is_zero()
    }

    fn eq(&self, other: &Self) -> bool {
        self.x.mul(&other.z).eq(&other.x.mul(&self.z))
            && self.y.mul(&other.z).eq(&other.y.mul(&self.z))
    }

    fn double(&self) -> Point {
        let b = self.x.add(&self.y).sq();
        let c = self.x.sq();
        let d = self.y.sq();
        let e = c.add(&d);
        let h = self.z.sq();
        let j = e.sub(&h.add(&h));
        Point {
            x: b.sub(&e).mul(&j),
            y: e.mul(&c.sub(&d)),
            z: e.mul(&j),
        }
    }

    fn add(&self, other: &Self) -> Point {
        let a = self.z.mul(&other.z);
        let b = a.sq();
        let c = self.x.mul(&other.x);
        let d = self.y.mul(&other.y);
        let e_pos = c.mul(&d).mul_small(39081);
        let f = b.add(&e_pos);
        let g = b.sub(&e_pos);
        let h = self.x.add(&self.y).mul(&other.x.add(&other.y));
        Point {
            x: a.mul(&f).mul(&h.sub(&c).sub(&d)),
            y: a.mul(&g).mul(&d.sub(&c)),
            z: f.mul(&g),
        }
    }

    /// Mixed addition: `self` (projective) + `other` (affine, `z = 1`) with precomputed `ox + oy`.
    /// Saves 1 field multiplication and 1 field addition per step.
    #[inline(always)]
    fn add_affine_precomp(&self, ox: &Fe, oy: &Fe, ox_plus_oy: &Fe) -> Point {
        let a = self.z;
        let b = a.sq();
        let c = self.x.mul(ox);
        let d = self.y.mul(oy);
        // e = d_curve * c * d where d_curve = -39081 mod p, so e_pos = 39081 * (c * d) = -e
        let e_pos = c.mul(&d).mul_small(39081);
        let f = b.add(&e_pos);
        let g = b.sub(&e_pos);
        let h = self.x.add(&self.y).mul(ox_plus_oy);
        Point {
            x: a.mul(&f).mul(&h.sub(&c).sub(&d)),
            y: a.mul(&g).mul(&d.sub(&c)),
            z: f.mul(&g),
        }
    }

    #[inline(always)]
    fn add_affine(&self, ox: &Fe, oy: &Fe) -> Point {
        self.add_affine_precomp(ox, oy, &ox.add(oy))
    }

    /// Constant-time fixed-base scalar multiplication via signed radix-16 digits in `[-8, 8]`
    /// over a precomputed affine table (zero secret-dependent branches; mixed addition).
    fn base_scalar_mul_table_ct(scalar_le: &[u8; 57], table: &[[AffinePoint; 8]; 114]) -> Point {
        let mut digits = [0i8; 114];
        let mut carry = 0i8;
        for i in 0..57 {
            let lo = (scalar_le[i] & 0x0f) as i8 + carry;
            let lo_ge8 = (lo >= 8) as i8;
            digits[i * 2] = lo - (lo_ge8 << 4);
            carry = lo_ge8;

            let hi = (scalar_le[i] >> 4) as i8 + carry;
            let hi_ge8 = (hi >= 8) as i8;
            digits[i * 2 + 1] = hi - (hi_ge8 << 4);
            carry = hi_ge8;
        }

        let mut acc = Point::IDENTITY;
        for (row, &d) in table.iter().zip(digits.iter()) {
            let neg = ((d as u8) >> 7) & 1;
            let abs = d.unsigned_abs();
            let mut chosen = AffinePoint::IDENTITY;
            for (j, &cand) in row.iter().enumerate() {
                let eq = (abs == (j as u8) + 1) as u8;
                chosen = AffinePoint::ct_select(chosen, cand, eq);
            }
            chosen.x = Fe::ct_select(chosen.x, chosen.x.neg(), neg);
            acc = acc.add_affine(&chosen.x, &chosen.y);
        }
        acc
    }

    /// Build 8-chunk (56-bit each) 4-bit wNAF affine table `[Q_q, 3 Q_q, 5 Q_q, 7 Q_q]`
    /// for `Q_q = 2^(56*q) * self` (`q = 0..8`), using a single Montgomery batch inversion (32 points).
    /// Cuts `scalar_mul_with_table` from 446 doublings down to 56 doublings!
    fn build_wnaf_comb_table(&self) -> [[(Fe, Fe, Fe, Fe); 4]; 8] {
        let mut proj = [Point::IDENTITY; 32];
        let mut q = *self;
        for chunk in 0..8 {
            let q2 = q.double();
            proj[chunk * 4] = q;
            for j in 1..4 {
                proj[chunk * 4 + j] = proj[chunk * 4 + j - 1].add(&q2);
            }
            if chunk < 7 {
                // Advance q by 2^56 (note q2 is already 2*q, so 55 more doublings).
                let mut next = q2;
                for _ in 0..55 {
                    next = next.double();
                }
                q = next;
            }
        }
        let aff = batch_to_affine_32(&proj);
        let mut out = [[(Fe::ZERO, Fe::ONE, Fe::ONE, Fe::ONE); 4]; 8];
        for chunk in 0..8 {
            for j in 0..4 {
                let (x, y) = aff[chunk * 4 + j];
                out[chunk][j] = (x, y, x.add(&y), y.sub(&x));
            }
        }
        out
    }

    /// Public-scalar multiplication using precomputed 8-chunk (56-bit) 4-bit wNAF affine comb table.
    /// Requires `scalar_le[56] == 0` (always true for `k < L < 2^446`), doing at most 56 doublings!
    fn scalar_mul_with_comb_table(table: &[[(Fe, Fe, Fe, Fe); 4]; 8], scalar_le: &[u8; 57]) -> Point {
        // Convert each 7-byte (56-bit) chunk to 4-bit wNAF of length 57 (digits in [-7, 7]).
        let mut nafs = [[0i8; 57]; 8];
        let mut top = 0usize;
        for chunk in 0..8 {
            let base = chunk * 7;
            let mut val: u64 = 0;
            for b in 0..7 {
                val |= (scalar_le[base + b] as u64) << (b * 8);
            }
            let mut i = 0usize;
            while val > 0 {
                if (val & 1) != 0 {
                    let mut d = (val & 15) as i32;
                    if d >= 8 {
                        d -= 16;
                        val = (val as i64 - d as i64) as u64;
                    } else {
                        val -= d as u64;
                    }
                    nafs[chunk][i] = d as i8;
                    if i > top {
                        top = i;
                    }
                }
                val >>= 1;
                i += 1;
            }
        }

        let mut acc = Point::IDENTITY;
        let mut started = false;
        for bit in (0..=top).rev() {
            if started {
                acc = acc.double();
            }
            for chunk in 0..8 {
                let d = nafs[chunk][bit];
                if d != 0 {
                    let (px, py, pxy, pyx) = table[chunk][(d.unsigned_abs() as usize - 1) / 2];
                    if !started {
                        acc = Point { x: if d > 0 { px } else { px.neg() }, y: py, z: Fe::ONE };
                        started = true;
                    } else if d > 0 {
                        acc = acc.add_affine_precomp(&px, &py, &pxy);
                    } else {
                        acc = acc.add_affine_precomp(&px.neg(), &py, &pyx);
                    }
                }
            }
        }
        acc
    }

    /// Fixed-base scalar multiplication using signed 8-bit (radix-256) precomputed affine table:
    /// at most 57 affine additions and 0 doublings (2× fewer additions than 4-bit unsigned).
    fn base_scalar_mul(scalar_le: &[u8; 57]) -> Point {
        static BASE_TABLE: OnceLock<Box<[[(Fe, Fe, Fe, Fe); 128]; 57]>> = OnceLock::new();
        static TOP_CARRY: OnceLock<(Fe, Fe, Fe)> = OnceLock::new();
        let table = BASE_TABLE.get_or_init(|| {
            let mut proj = Vec::with_capacity(57 * 128 + 1);
            let mut base = Point::BASE;
            for _ in 0..57 {
                let mut row = [Point::IDENTITY; 128];
                row[0] = base;
                for j in 1..128 {
                    row[j] = if (j + 1) % 2 == 0 {
                        row[(j + 1) / 2 - 1].double()
                    } else {
                        row[j - 1].add(&base)
                    };
                }
                base = row[127].double(); // 256 * base
                proj.extend_from_slice(&row);
            }
            proj.push(base); // 2^456 * B for potential final signed carry
            // Montgomery batch inversion: 1 field inversion for all 7,297 points.
            let n = proj.len();
            let mut prefix = Vec::with_capacity(n);
            let mut acc = Fe::ONE;
            for p in &proj {
                acc = acc.mul(&p.z);
                prefix.push(acc);
            }
            let mut inv = acc.inv();
            let mut aff = vec![(Fe::ZERO, Fe::ONE); n];
            for idx in (0..n).rev() {
                let z_inv = if idx == 0 { inv } else { inv.mul(&prefix[idx - 1]) };
                inv = inv.mul(&proj[idx].z);
                aff[idx] = (proj[idx].x.mul(&z_inv), proj[idx].y.mul(&z_inv));
            }
            let (tx, ty) = aff[n - 1];
            let _ = TOP_CARRY.set((tx, ty, tx.add(&ty)));
            let mut tbl = Box::new([[(Fe::ZERO, Fe::ONE, Fe::ONE, Fe::ONE); 128]; 57]);
            for w in 0..57 {
                for j in 0..128 {
                    let (x, y) = aff[w * 128 + j];
                    tbl[w][j] = (x, y, x.add(&y), y.sub(&x));
                }
            }
            tbl
        });
        let mut acc = Point::IDENTITY;
        let mut started = false;
        let mut carry = 0i32;
        for (i, &byte) in scalar_le.iter().enumerate() {
            let mut v = byte as i32 + carry;
            if v > 128 {
                v -= 256;
                carry = 1;
            } else {
                carry = 0;
            }
            if v != 0 {
                let idx = (v.unsigned_abs() as usize) - 1;
                let (px, py, pxy, pyx) = table[i][idx];
                if !started {
                    acc = Point { x: if v > 0 { px } else { px.neg() }, y: py, z: Fe::ONE };
                    started = true;
                } else if v > 0 {
                    acc = acc.add_affine_precomp(&px, &py, &pxy);
                } else {
                    acc = acc.add_affine_precomp(&px.neg(), &py, &pyx);
                }
            }
        }
        if carry != 0 {
            let (tx, ty, txy) = TOP_CARRY.get().expect("initialized");
            acc = if started {
                acc.add_affine_precomp(tx, ty, txy)
            } else {
                Point { x: *tx, y: *ty, z: Fe::ONE }
            };
        }
        acc
    }

    fn encode(&self) -> [u8; 57] {
        let z_inv = self.z.inv();
        let x = self.x.mul(&z_inv).canonical();
        let y = self.y.mul(&z_inv).canonical();
        let mut out = [0u8; 57];
        out[..56].copy_from_slice(&y.to_bytes());
        out[56] = ((x.0[0] & 1) as u8) << 7;
        out
    }

    fn decode(bytes: &[u8; 57]) -> Option<Point> {
        if bytes[56] & 0x7f != 0 {
            return None;
        }
        let x_sign = bytes[56] >> 7;
        let y_bytes: &[u8; 56] = bytes[..56].try_into().expect("56 bytes");
        let y = Fe::from_bytes(y_bytes);
        // Check y < p directly:
        let y_can = y.canonical();
        if y.0 != y_can.0 {
            return None;
        }
        let y2 = y_can.sq();
        let u = y2.sub(&Fe::ONE);
        let v = y2.mul_small(39081).neg().sub(&Fe::ONE);
        let mut x = Fe::sqrt_ratio(&u, &v);
        if !x.sq().mul(&v).eq(&u) {
            return None;
        }
        x = x.canonical();
        if x.is_zero() && x_sign == 1 {
            return None;
        }
        if ((x.0[0] & 1) as u8) != x_sign {
            x = x.neg().canonical();
        }
        Some(Point { x, y: y_can, z: Fe::ONE })
    }
}

fn shake256_114(parts: &[&[u8]]) -> [u8; 114] {
    let mut s = Sponge::shake256();
    for p in parts {
        s.absorb(p);
    }
    s.finish_shake();
    let mut out = [0u8; 114];
    s.squeeze(&mut out);
    out
}

fn dom4(context: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + context.len());
    out.extend_from_slice(b"SigEd448");
    out.push(0x00);
    out.push(context.len() as u8);
    out.extend_from_slice(context);
    out
}

/// Fast variable-time modular reduction of `<= 114`-byte little-endian integer modulo Ed448 order
/// `L = 2^446 - C` where `C = 0x8335dc163bb124b65129c96fde933d8d723a70aadc873d6d54a7bb0d` (224 bits).
/// Replaces constant-time 1024-bit `U1024::rem`.
const ED448_L_U64: [u64; 7] = [
    u64::from_le_bytes([0xf3, 0x44, 0x58, 0xab, 0x92, 0xc2, 0x78, 0x23]),
    u64::from_le_bytes([0x55, 0x8f, 0xc5, 0x8d, 0x72, 0xc2, 0x6c, 0x21]),
    u64::from_le_bytes([0x90, 0x36, 0xd6, 0xae, 0x49, 0xdb, 0x4e, 0xc4]),
    u64::from_le_bytes([0xe9, 0x23, 0xca, 0x7c, 0xff, 0xff, 0xff, 0xff]),
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
    0x3fff_ffff_ffff_ffff,
];
/// `C = 2^446 - L` in 4 little-endian `u64` limbs (`C < 2^224`).
const ED448_C_U64: [u64; 4] = [
    0xdc87_3d6d_54a7_bb0d,
    0xde93_3d8d_723a_70aa,
    0x3bb1_24b6_5129_c96f,
    0x0000_0000_8335_dc16,
];

/// Reduce a 15-limb (`<= 960`-bit) little-endian integer modulo `L = 2^446 - C`.
/// Uses `2^446 ≡ C (mod L)` repeatedly until value < `2^446`, then at most one subtraction of `L`.
fn reduce_mod_l(limbs: [u64; 15]) -> [u8; 57] {
    let mut x = limbs;
    // Step 1: fold bits >= 446 (upper limbs) into lower 446 bits:
    // After 1st fold: max bit-length <= 514 + 224 = 738 bits.
    // After 2nd fold: max bit-length <= 292 + 224 = 516 bits.
    // After 3rd fold: max bit-length <= 70 + 224 = 294 bits -> <= 447 bits!
    // After 4th fold: strictly < 2^446 + C < 2*L.
    for _ in 0..4 {
        // Extract hi = x >> 446 (starts at bit 62 of limb 6).
        let mut hi = [0u64; 9];
        for i in 0..8 {
            hi[i] = (x[6 + i] >> 62) | (x[7 + i] << 2);
        }
        hi[8] = x[14] >> 62;
        if hi.iter().all(|&w| w == 0) {
            break;
        }
        // Keep low 446 bits in x[0..7], zero upper limbs.
        x[6] &= 0x3fff_ffff_ffff_ffff;
        for w in &mut x[7..] {
            *w = 0;
        }
        // x += hi * C (hi has 9 limbs, C has 4 limbs -> max 13 limbs).
        for i in 0..9 {
            let h = hi[i] as u128;
            if h == 0 {
                continue;
            }
            let mut carry = 0u128;
            for j in 0..4 {
                let prod = h * (ED448_C_U64[j] as u128) + (x[i + j] as u128) + carry;
                x[i + j] = prod as u64;
                carry = prod >> 64;
            }
            let mut k = i + 4;
            while carry != 0 {
                let sum = (x[k] as u128) + carry;
                x[k] = sum as u64;
                carry = sum >> 64;
                k += 1;
            }
        }
    }
    // Now x < 2^446; subtract L if x >= L.
    let mut ge = true;
    for i in (0..7).rev() {
        if x[i] < ED448_L_U64[i] {
            ge = false;
            break;
        }
        if x[i] > ED448_L_U64[i] {
            break;
        }
    }
    if ge {
        let mut borrow = 0u128;
        for i in 0..7 {
            let (d1, b1) = x[i].overflowing_sub(ED448_L_U64[i]);
            let (d2, b2) = d1.overflowing_sub(borrow as u64);
            x[i] = d2;
            borrow = u128::from(b1) + u128::from(b2);
        }
    }
    let mut out = [0u8; 57];
    for i in 0..7 {
        out[i * 8..i * 8 + 8].copy_from_slice(&x[i].to_le_bytes());
    }
    out[56] = 0;
    out
}

fn le_to_scalar_mod_l(bytes: &[u8]) -> [u8; 57] {
    let mut le = [0u8; 120];
    le[..bytes.len()].copy_from_slice(bytes);
    let mut limbs = [0u64; 15];
    for i in 0..15 {
        limbs[i] = u64::from_le_bytes(le[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    }
    reduce_mod_l(limbs)
}

fn le_57_lt_l(s: &[u8; 57]) -> bool {
    // Compare little-endian 57-byte integer against ED448_L_LE from MSB down.
    for i in (0..57).rev() {
        if s[i] < ED448_L_LE[i] {
            return true;
        }
        if s[i] > ED448_L_LE[i] {
            return false;
        }
    }
    false
}

fn ed448_expand_seed(seed: &[u8; 57]) -> ([u8; 57], [u8; 57]) {
    let h = shake256_114(&[seed]);
    let mut s = [0u8; 57];
    s.copy_from_slice(&h[..57]);
    s[0] &= 0xfc;
    s[55] |= 0x80;
    s[56] = 0x00;
    let mut prefix = [0u8; 57];
    prefix.copy_from_slice(&h[57..]);
    (s, prefix)
}

pub(super) fn ed448_public_of(seed: &[u8]) -> JsResult<Vec<u8>> {
    let seed: &[u8; 57] = seed.try_into().map_err(|_| data_error("Invalid Ed448 private key"))?;
    let (s, _) = ed448_expand_seed(seed);
    Ok(Point::base_scalar_mul(&s).encode().to_vec())
}

pub(super) struct Ed448SigningKey {
    s_bytes: [u8; 57],
    prefix: [u8; 57],
    a_bytes: [u8; 57],
}

impl Drop for Ed448SigningKey {
    fn drop(&mut self) {
        use crypto_bigint::zeroize::Zeroize;
        self.s_bytes.zeroize();
        self.prefix.zeroize();
    }
}

pub(super) fn ed448_expand_signing(seed: &[u8]) -> JsResult<Ed448SigningKey> {
    let seed: &[u8; 57] = seed.try_into().map_err(|_| data_error("Invalid Ed448 private key"))?;
    let (s_bytes, prefix) = ed448_expand_seed(seed);
    let a_bytes = Point::base_scalar_mul(&s_bytes).encode();
    Ok(Ed448SigningKey { s_bytes, prefix, a_bytes })
}

pub(super) fn ed448_sign_cached(key: &Ed448SigningKey, data: &[u8], context: &[u8]) -> JsResult<Vec<u8>> {
    if context.len() > 255 {
        return Err(operation_error("The Ed448 context must be at most 255 bytes"));
    }
    let dom = dom4(context);

    let r_hash = shake256_114(&[&dom, &key.prefix, data]);
    let r_bytes = le_to_scalar_mod_l(&r_hash);
    let r_point = Point::base_scalar_mul(&r_bytes).encode();

    let k_hash = shake256_114(&[&dom, &r_point, &key.a_bytes, data]);
    let k_bytes = le_to_scalar_mod_l(&k_hash);

    // Compute S = (r + k * s) mod L using fast Solinas reduction (no 1024-bit division).
    let to_limbs = |le: &[u8; 57]| -> [u64; 8] {
        let mut buf = [0u8; 64];
        buf[..57].copy_from_slice(le);
        let mut out = [0u64; 8];
        for i in 0..8 {
            out[i] = u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
        }
        out
    };
    let r_limbs = to_limbs(&r_bytes);
    let k_limbs = to_limbs(&k_bytes);
    let s_limbs = to_limbs(&key.s_bytes);
    let mut acc = [0u64; 15];
    acc[..8].copy_from_slice(&r_limbs);
    for i in 0..7 {
        let ki = k_limbs[i] as u128;
        let mut carry = 0u128;
        for j in 0..7 {
            let prod = ki * (s_limbs[j] as u128) + (acc[i + j] as u128) + carry;
            acc[i + j] = prod as u64;
            carry = prod >> 64;
        }
        let mut idx = i + 7;
        while carry != 0 {
            let sum = (acc[idx] as u128) + carry;
            acc[idx] = sum as u64;
            carry = sum >> 64;
            idx += 1;
        }
    }
    let s_out = reduce_mod_l(acc);

    let mut sig = Vec::with_capacity(114);
    sig.extend_from_slice(&r_point);
    sig.extend_from_slice(&s_out);
    Ok(sig)
}

#[cfg(test)]
pub(super) fn ed448_sign(seed: &[u8], data: &[u8], context: &[u8]) -> JsResult<Vec<u8>> {
    ed448_sign_cached(&ed448_expand_signing(seed)?, data, context)
}

pub(super) struct Ed448VerifyingKey {
    public: [u8; 57],
    comb_table: Option<Box<[[(Fe, Fe, Fe, Fe); 4]; 8]>>,
}

fn batch_to_affine_32(pts: &[Point; 32]) -> [(Fe, Fe); 32] {
    let mut prefix = [Fe::ONE; 32];
    let mut acc = Fe::ONE;
    for i in 0..32 {
        acc = acc.mul(&pts[i].z);
        prefix[i] = acc;
    }
    let mut inv = acc.inv();
    let mut out = [(Fe::ZERO, Fe::ONE); 32];
    for i in (0..32).rev() {
        let z_inv = if i == 0 { inv } else { inv.mul(&prefix[i - 1]) };
        inv = inv.mul(&pts[i].z);
        out[i] = (pts[i].x.mul(&z_inv), pts[i].y.mul(&z_inv));
    }
    out
}

pub(super) fn ed448_parse_verifying(public: &[u8]) -> JsResult<Ed448VerifyingKey> {
    let public: [u8; 57] = public.try_into().map_err(|_| data_error("Invalid Ed448 public key"))?;
    // Reject small-order public key (cofactor h = 4).
    let comb_table = Point::decode(&public)
        .filter(|p| !p.double().double().is_identity())
        .map(|p| Box::new(p.build_wnaf_comb_table()));
    Ok(Ed448VerifyingKey { public, comb_table })
}

pub(super) fn ed448_verify_cached(
    key: &Ed448VerifyingKey,
    signature: &[u8],
    data: &[u8],
    context: &[u8],
) -> JsResult<bool> {
    if context.len() > 255 {
        return Err(operation_error("The Ed448 context must be at most 255 bytes"));
    }
    let Some(a_table) = key.comb_table.as_deref() else {
        return Ok(false);
    };
    if signature.len() != 114 {
        return Ok(false);
    }
    let r_bytes: &[u8; 57] = signature[..57].try_into().expect("57 bytes");
    let s_bytes: &[u8; 57] = signature[57..].try_into().expect("57 bytes");
    if !le_57_lt_l(s_bytes) {
        return Ok(false);
    }
    let Some(r_point) = Point::decode(r_bytes) else {
        return Ok(false);
    };
    // Reject small-order R (cofactor h = 4).
    if r_point.double().double().is_identity() {
        return Ok(false);
    }

    let dom = dom4(context);
    let k_hash = shake256_114(&[&dom, r_bytes, &key.public, data]);
    let k_bytes = le_to_scalar_mod_l(&k_hash);

    let lhs = Point::base_scalar_mul(s_bytes);
    let rhs = Point::scalar_mul_with_comb_table(a_table, &k_bytes).add_affine(&r_point.x, &r_point.y);
    Ok(lhs.eq(&rhs))
}

#[cfg(test)]
pub(super) fn ed448_verify(public: &[u8], signature: &[u8], data: &[u8], context: &[u8]) -> JsResult<bool> {
    ed448_verify_cached(&ed448_parse_verifying(public)?, signature, data, context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn x448_matches_rfc_7748_vectors() {
        // RFC 7748 Section 6.2
        let a_priv: [u8; 56] = hex(
            "9a8f4925d1519f5775cf46b04b5800d4ee9ee8bae8bc5565d498c28dd9c9baf574a9419744897391006382a6f127ab1d9ac2d8c0a598726b",
        )
        .try_into()
        .unwrap();
        let a_pub_expected = hex(
            "9b08f7cc31b7e3e67d22d5aea121074a273bd2b83de09c63faa73d2c22c5d9bbc836647241d953d40c5b12da88120d53177f80e532c41fa0",
        );
        let b_priv: [u8; 56] = hex(
            "1c306a7ac2a0e2e0990b294470cba339e6453772b075811d8fad0d1d6927c120bb5ee8972b0d3e21374c9c921b09d1b0366f10b65173992d",
        )
        .try_into()
        .unwrap();
        let b_pub_expected = hex(
            "3eb7a829b0cd20f5bcfc0b599b6feccf6da4627107bdb0d4f345b43027d8b972fc3e34fb4232a13ca706dcb57aec3dae07bdc1c67bf33609",
        );
        let shared_expected = hex(
            "07fff4181ac6cc95ec1c16a94a0f74d12da232ce40a77552281d282bb60c0b56fd2464c335543936521c24403085d59a449a5037514a879d",
        );

        let a_pub = x448_public_of(&a_priv).unwrap();
        let b_pub = x448_public_of(&b_priv).unwrap();
        assert_eq!(a_pub, a_pub_expected);
        assert_eq!(b_pub, b_pub_expected);
        assert_eq!(x448_derive(&a_priv, &b_pub).unwrap(), shared_expected);
        assert_eq!(x448_derive(&b_priv, &a_pub).unwrap(), shared_expected);
        // Zero public key -> OperationError
        assert!(x448_derive(&a_priv, &[0u8; 56]).is_err());
    }

    #[test]
    fn ed448_matches_rfc_8032_and_wpt_vectors() {
        // RFC 8032 Section 7.4 empty message test 1
        let seed = hex(
            "6c82a562cb808d10d632be89c8513ebf6c929f34ddfa8c9f63c9960ef6e348a3528c8a3fcc2f044e39a3fc5b94492f8f032e7549a20098f95b",
        );
        let expected_pub = hex(
            "5fd7449b59b461fd2ce787ec616ad46a1da1342485a70e1f8a0ea75d80e96778edf124769b46c7061bd6783df1e50f6cd1fa1abeafe8256180",
        );
        assert_eq!(ed448_public_of(&seed).unwrap(), expected_pub);

        // WPT okp_key_fixtures.js + eddsa_vectors.js Ed448 vector:
        let wpt_seed: [u8; 57] = [
            14, 255, 3, 69, 140, 40, 224, 23, 156, 82, 29, 227, 18, 201, 105, 183, 131, 67, 72, 236,
            171, 153, 26, 96, 227, 178, 233, 167, 158, 76, 217, 228, 128, 239, 41, 23, 18, 210, 200,
            61, 4, 114, 114, 213, 201, 244, 40, 102, 79, 105, 109, 38, 112, 69, 143, 29, 46,
        ];
        let wpt_pub: [u8; 57] = [
            171, 75, 184, 133, 253, 125, 44, 90, 242, 78, 131, 113, 12, 255, 160, 199, 74, 87, 226,
            116, 128, 29, 178, 5, 123, 11, 220, 94, 160, 50, 182, 254, 107, 199, 139, 128, 69, 54, 90,
            235, 38, 232, 110, 31, 20, 253, 52, 157, 7, 196, 132, 149, 245, 164, 106, 90, 128,
        ];
        let wpt_msg: [u8; 64] = [
            43, 126, 208, 188, 119, 149, 105, 74, 180, 172, 211, 89, 3, 254, 140, 215, 216, 15, 106,
            28, 134, 136, 166, 195, 65, 68, 9, 69, 117, 20, 161, 69, 120, 85, 187, 178, 25, 227, 10,
            27, 238, 168, 254, 134, 144, 130, 217, 159, 200, 40, 47, 144, 80, 208, 36, 229, 158, 175,
            7, 48, 186, 157, 183, 10,
        ];
        let wpt_sig: [u8; 114] = [
            118, 137, 126, 140, 80, 172, 107, 17, 50, 115, 92, 9, 197, 95, 80, 108, 1, 73, 210, 103,
            124, 117, 102, 79, 139, 193, 11, 130, 111, 189, 157, 240, 160, 60, 217, 134, 188, 232, 51,
            158, 100, 199, 209, 114, 14, 169, 54, 23, 132, 220, 115, 131, 119, 101, 172, 41, 128, 192,
            218, 192, 129, 74, 139, 193, 135, 209, 201, 201, 7, 197, 220, 192, 121, 86, 248, 91, 112,
            147, 15, 228, 45, 231, 100, 23, 114, 23, 203, 45, 82, 186, 183, 193, 222, 190, 12, 168,
            156, 206, 203, 205, 99, 247, 2, 90, 42, 90, 87, 43, 157, 35, 176, 100, 47, 0,
        ];

        assert_eq!(ed448_public_of(&wpt_seed).unwrap(), wpt_pub);
        assert_eq!(ed448_sign(&wpt_seed, &wpt_msg, &[]).unwrap(), wpt_sig);
        assert!(ed448_verify(&wpt_pub, &wpt_sig, &wpt_msg, &[]).unwrap());
        assert!(!ed448_verify(&wpt_pub, &wpt_sig, b"wrong", &[]).unwrap());

        // Context string test
        let ctx_sig = ed448_sign(&seed, b"hello", b"ctx").unwrap();
        let ctx_pub = ed448_public_of(&seed).unwrap();
        assert!(ed448_verify(&ctx_pub, &ctx_sig, b"hello", b"ctx").unwrap());
        assert!(!ed448_verify(&ctx_pub, &ctx_sig, b"hello", b"").unwrap());
    }
}
