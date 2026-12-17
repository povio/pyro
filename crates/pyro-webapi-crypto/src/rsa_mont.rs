//! Stack-allocated fixed-limb Montgomery arithmetic for RSA CRT and prime generation.
//!
//! Specializes standard prime sizes (`N = 8, 16, 24, 32` 64-bit limbs -> 512/1024/1536/2048-bit
//! primes, i.e., RSA-1024/2048/3072/4096) with:
//! - Dedicated SOS Montgomery squaring (~45% fewer multiplications than `mul(a, a)`),
//! - Constant-time 5-bit fixed-window exponentiation for private CRT operations,
//! - Variable-time base-2 square-and-double Miller-Rabin pre-screening for prime generation.

use crypto_bigint::BoxedUint;
use crypto_bigint::zeroize::Zeroize;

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
    (wide as u64, ((wide >> 127) as u64))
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
    // Keep `diff` if `extra_hi != 0 || borrow == 0` (i.e. `a + extra_hi*2^(64N) >= m`).
    let use_diff = extra_hi | (borrow ^ 1);
    let mask = 0u64.wrapping_sub(use_diff & 1);
    for i in 0..N {
        a[i] = (a[i] & !mask) | (diff[i] & mask);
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

pub(super) struct Mont<const N: usize> {
    m: [u64; N],
    m0_inv: u64,
    r: [u64; N],
    r2: [u64; N],
}

impl<const N: usize> Drop for Mont<N> {
    fn drop(&mut self) {
        self.m.zeroize();
        self.m0_inv.zeroize();
        self.r.zeroize();
        self.r2.zeroize();
    }
}

impl<const N: usize> Mont<N> {
    /// Construct Montgomery parameters for odd modulus `m` (with `r` and `r2`).
    pub(super) fn new(m: [u64; N]) -> Self {
        let m0_inv = compute_m0_inv(m[0]);
        let r = Self::compute_r(&m);
        let mut r2 = r;
        for _ in 0..(64 * N) {
            r2 = double_mod(&r2, &m);
        }
        Self { m, m0_inv, r, r2 }
    }

    /// Lightweight constructor for Miller-Rabin base-2 (skips computing `r2`).
    pub(super) fn new_for_base2(m: [u64; N]) -> Self {
        let m0_inv = compute_m0_inv(m[0]);
        let r = Self::compute_r(&m);
        Self { m, m0_inv, r, r2: [0; N] }
    }

    fn compute_r(m: &[u64; N]) -> [u64; N] {
        // Fast path when MSB of `m` is set (true for all RSA primes with bits == 64*N):
        // 2^(64*N) mod m = 2^(64*N) - m = (!m) + 1.
        if (m[N - 1] >> 63) != 0 {
            let mut r = [0u64; N];
            let mut borrow = 0u64;
            for i in 0..N {
                let (d, b) = sbb(0, m[i], borrow);
                r[i] = d;
                borrow = b;
            }
            return r;
        }
        let mut r = [0u64; N];
        r[0] = 1;
        for _ in 0..(64 * N) {
            r = double_mod(&r, m);
        }
        r
    }

    /// Constant-time CIOS Montgomery multiplication: `a * b * R^-1 mod m`.
    #[inline]
    pub(super) fn mul(&self, a: &[u64; N], b: &[u64; N]) -> [u64; N] {
        let mut t = [0u64; N];
        let mut t_hi = 0u64;
        for i in 0..N {
            let ai = a[i];
            let mut c = 0u64;
            for j in 0..N {
                let (lo, hi) = mac(t[j], ai, b[j], c);
                t[j] = lo;
                c = hi;
            }
            let (t_top, c2) = adc(t_hi, c, 0);

            let q = t[0].wrapping_mul(self.m0_inv);
            let (_, mut c) = mac(t[0], q, self.m[0], 0);
            for j in 1..N {
                let (lo, hi) = mac(t[j], q, self.m[j], c);
                t[j - 1] = lo;
                c = hi;
            }
            let (lo, hi) = adc(t_top, c, 0);
            t[N - 1] = lo;
            t_hi = c2 + hi;
        }
        sub_if_ge(&mut t, &self.m, t_hi);
        t
    }

    /// Dedicated SOS Montgomery squaring: `a^2 * R^-1 mod m` (~45% fewer muls than `mul(a, a)`).
    #[inline]
    pub(super) fn sq(&self, a: &[u64; N]) -> [u64; N] {
        // Compute 2N-limb product in stack arrays: low half `lo[0..N]`, high half `hi[0..N]`.
        let mut lo = [0u64; N];
        let mut hi = [0u64; N];

        // 1. Off-diagonal terms a[i] * a[j] for j > i.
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
            let k = i + N;
            hi[k - N] = c;
        }

        // 2. Shift off-diagonal sum left by 1 bit.
        let mut carry = 0u64;
        for i in 0..N {
            let nc = lo[i] >> 63;
            lo[i] = (lo[i] << 1) | carry;
            carry = nc;
        }
        for i in 0..N {
            let nc = hi[i] >> 63;
            hi[i] = (hi[i] << 1) | carry;
            carry = nc;
        }

        // 3. Add diagonal terms a[i] * a[i].
        let mut c = 0u64;
        for i in 0..N {
            let sq = (a[i] as u128) * (a[i] as u128);
            let sq_lo = sq as u64;
            let sq_hi = (sq >> 64) as u64;
            let k0 = 2 * i;
            let (d0, c0) = if k0 < N {
                let (v, nc) = adc(lo[k0], sq_lo, c);
                lo[k0] = v;
                (v, nc)
            } else {
                let (v, nc) = adc(hi[k0 - N], sq_lo, c);
                hi[k0 - N] = v;
                (v, nc)
            };
            let _ = d0;
            let k1 = k0 + 1;
            let (_, c1) = if k1 < N {
                let (v, nc) = adc(lo[k1], sq_hi, c0);
                lo[k1] = v;
                (v, nc)
            } else {
                let (v, nc) = adc(hi[k1 - N], sq_hi, c0);
                hi[k1 - N] = v;
                (v, nc)
            };
            c = c1;
        }

        // 4. Montgomery reduction of (lo, hi) modulo m.
        let mut top_carry = 0u64;
        for i in 0..N {
            let q = lo[i].wrapping_mul(self.m0_inv);
            let (_, mut rc) = mac(lo[i], q, self.m[0], 0);
            for j in 1..N {
                let k = i + j;
                let dst = if k < N { &mut lo[k] } else { &mut hi[k - N] };
                let (v, nc) = mac(*dst, q, self.m[j], rc);
                *dst = v;
                rc = nc;
            }
            // Propagate rc into hi[i..N] and top_carry.
            let (v, mut pc) = adc(hi[i], rc, top_carry);
            hi[i] = v;
            top_carry = pc;
            // Note: top_carry holds carry out of hi[i], propagated into hi[i+1] on next iteration
            // except on last iteration where it becomes extra_hi!
            let _ = &mut pc;
        }
        sub_if_ge(&mut hi, &self.m, top_carry);
        hi
    }

    /// Constant-time 5-bit fixed-window modular exponentiation: `base_raw^exp mod m`.
    pub(super) fn pow_ct(&self, base_raw: &[u64; N], exp: &[u64; N]) -> [u64; N] {
        let base = self.mul(base_raw, &self.r2);
        let mut table = [[0u64; N]; 32];
        table[0] = self.r;
        table[1] = base;
        for i in 2..32 {
            table[i] = if i % 2 == 0 {
                self.sq(&table[i / 2])
            } else {
                self.mul(&table[i - 1], &base)
            };
        }

        let total_bits = 64 * N;
        let top_bits = total_bits % 5;
        let mut acc = self.r;
        let mut started = false;

        let read_bits = |bit_pos: usize, width: usize| -> usize {
            let mut val = 0usize;
            for b in 0..width {
                let idx = bit_pos + b;
                let bit = ((exp[idx / 64] >> (idx % 64)) & 1) as usize;
                val |= bit << b;
            }
            val
        };

        let ct_lookup = |idx: usize| -> [u64; N] {
            let mut out = [0u64; N];
            for (k, entry) in table.iter().enumerate() {
                let eq = ((k ^ idx) == 0) as u64;
                let mask = 0u64.wrapping_sub(eq);
                for j in 0..N {
                    out[j] |= entry[j] & mask;
                }
            }
            out
        };

        if top_bits != 0 {
            let w = read_bits(total_bits - top_bits, top_bits);
            acc = ct_lookup(w);
            started = true;
        }

        let mut bit = total_bits - top_bits;
        while bit >= 5 {
            bit -= 5;
            if started {
                acc = self.sq(&acc);
                acc = self.sq(&acc);
                acc = self.sq(&acc);
                acc = self.sq(&acc);
                acc = self.sq(&acc);
            }
            let w = read_bits(bit, 5);
            let entry = ct_lookup(w);
            if started {
                acc = self.mul(&acc, &entry);
            } else {
                acc = entry;
                started = true;
            }
        }

        // Convert out of Montgomery form: acc * 1 * R^-1 mod m.
        let mut one = [0u64; N];
        one[0] = 1;
        let res = self.mul(&acc, &one);
        table.zeroize();
        res
    }

    /// Fast variable-time Miller-Rabin base-2 test for odd candidate `self.m >= 5`.
    /// Uses binary square-and-double (zero multiplications for 1-bits; dedicated SOS squaring).
    pub(super) fn is_base2_strong_probable_prime(&self) -> bool {
        // Compute m - 1 = 2^s * d with d odd.
        let mut d = self.m;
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
        // Shift d right by s bits.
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

        // Find highest set bit of d.
        let mut top_bit = 0usize;
        for i in (0..N).rev() {
            if d[i] != 0 {
                top_bit = i * 64 + (63 - d[i].leading_zeros() as usize);
                break;
            }
        }

        // Compute 2^d * R mod m via binary square-and-double.
        let mut acc = self.r; // 1 * R mod m
        for bit in (0..=top_bit).rev() {
            acc = self.sq(&acc);
            if ((d[bit / 64] >> (bit % 64)) & 1) != 0 {
                acc = double_mod(&acc, &self.m);
            }
        }

        // neg_r = m - r (-1 in Montgomery form).
        let mut neg_r = [0u64; N];
        let mut borrow = 0u64;
        for i in 0..N {
            let (v, b) = sbb(self.m[i], self.r[i], borrow);
            neg_r[i] = v;
            borrow = b;
        }

        if acc == self.r || acc == neg_r {
            return true;
        }
        for _ in 1..s {
            acc = self.sq(&acc);
            if acc == neg_r {
                return true;
            }
            if acc == self.r {
                return false;
            }
        }
        false
    }
}

pub(super) fn boxed_to_limbs<const N: usize>(x: &BoxedUint) -> Option<[u64; N]> {
    let bytes = x.to_le_bytes();
    let max_bytes = N * 8;
    if bytes.len() > max_bytes && bytes[max_bytes..].iter().any(|&b| b != 0) {
        return None;
    }
    let mut out = [0u64; N];
    let take = bytes.len().min(max_bytes);
    for (i, chunk) in bytes[..take].chunks(8).enumerate() {
        let mut buf = [0u8; 8];
        buf[..chunk.len()].copy_from_slice(chunk);
        out[i] = u64::from_le_bytes(buf);
    }
    Some(out)
}

pub(super) fn limbs_to_boxed<const N: usize>(limbs: &[u64; N], precision: u32) -> BoxedUint {
    let mut bytes = [0u8; 256]; // up to N=32 (2048 bits)
    let len = N * 8;
    for i in 0..N {
        bytes[i * 8..i * 8 + 8].copy_from_slice(&limbs[i].to_le_bytes());
    }
    let mut slice = &bytes[..len];
    let target_bytes = (precision as usize).div_ceil(8);
    if slice.len() > target_bytes {
        slice = &slice[..target_bytes];
    }
    BoxedUint::from_le_slice(slice, precision).expect("precision fits limbs")
}

/// Dispatch constant-time modular exponentiation `base^exp mod modulus` to `Mont<N>` for standard sizes.
pub(super) enum FastMont {
    L8(Box<Mont<8>>),
    L16(Box<Mont<16>>),
    L24(Box<Mont<24>>),
    L32(Box<Mont<32>>),
}

impl FastMont {
    pub(super) fn new(modulus: &BoxedUint) -> Option<Self> {
        let bits = modulus.bits_vartime();
        if bits <= 512 {
            Some(Self::L8(Box::new(Mont::<8>::new(boxed_to_limbs(modulus)?))))
        } else if bits <= 1024 {
            Some(Self::L16(Box::new(Mont::<16>::new(boxed_to_limbs(modulus)?))))
        } else if bits <= 1536 {
            Some(Self::L24(Box::new(Mont::<24>::new(boxed_to_limbs(modulus)?))))
        } else if bits <= 2048 {
            Some(Self::L32(Box::new(Mont::<32>::new(boxed_to_limbs(modulus)?))))
        } else {
            None
        }
    }

    pub(super) fn pow_ct(&self, base: &BoxedUint, exp: &BoxedUint, precision: u32) -> Option<BoxedUint> {
        match self {
            Self::L8(m) => {
                let b = boxed_to_limbs::<8>(base)?;
                let e = boxed_to_limbs::<8>(exp)?;
                let r = m.pow_ct(&b, &e);
                Some(limbs_to_boxed(&r, precision))
            }
            Self::L16(m) => {
                let b = boxed_to_limbs::<16>(base)?;
                let e = boxed_to_limbs::<16>(exp)?;
                let r = m.pow_ct(&b, &e);
                Some(limbs_to_boxed(&r, precision))
            }
            Self::L24(m) => {
                let b = boxed_to_limbs::<24>(base)?;
                let e = boxed_to_limbs::<24>(exp)?;
                let r = m.pow_ct(&b, &e);
                Some(limbs_to_boxed(&r, precision))
            }
            Self::L32(m) => {
                let b = boxed_to_limbs::<32>(base)?;
                let e = boxed_to_limbs::<32>(exp)?;
                let r = m.pow_ct(&b, &e);
                Some(limbs_to_boxed(&r, precision))
            }
        }
    }
}

/// Fast base-2 strong probable prime pre-screen for any candidate up to 2048 bits.
/// Returns `Some(false)` if definitely composite, `Some(true)` if base-2 SPP, `None` if >2048 bits.
pub(super) fn fast_base2_spp(candidate: &BoxedUint) -> Option<bool> {
    let bits = candidate.bits_vartime();
    if bits <= 512 {
        let m = boxed_to_limbs::<8>(candidate)?;
        Some(Mont::<8>::new_for_base2(m).is_base2_strong_probable_prime())
    } else if bits <= 1024 {
        let m = boxed_to_limbs::<16>(candidate)?;
        Some(Mont::<16>::new_for_base2(m).is_base2_strong_probable_prime())
    } else if bits <= 1536 {
        let m = boxed_to_limbs::<24>(candidate)?;
        Some(Mont::<24>::new_for_base2(m).is_base2_strong_probable_prime())
    } else if bits <= 2048 {
        let m = boxed_to_limbs::<32>(candidate)?;
        Some(Mont::<32>::new_for_base2(m).is_base2_strong_probable_prime())
    } else {
        None
    }
}
