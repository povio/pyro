//! Curve448 field arithmetic, X448 (RFC 7748) and Ed448 (RFC 8032) for Web Crypto.
//!
//! Field elements are represented in radix 2^56 (`[u64; 8]`) modulo
//! p = 2^448 - 2^224 - 1 (the Goldilocks prime).

use super::{data_error, keccak::Sponge, operation_error};
use crypto_bigint::{NonZero, U1024};
use pyro_js::JsResult;
use std::sync::OnceLock;

const MASK56: u64 = (1u64 << 56) - 1;
const TWO_P: [u64; 8] = [
    MASK56 - 1,
    MASK56,
    MASK56,
    MASK56,
    MASK56 - 2,
    MASK56,
    MASK56,
    2 * MASK56 + 1,
];

/// Ed448 curve parameter d = -39081 mod p.
const ED448_D: Fe = Fe([
    0xffffffffff6756,
    0xffffffffffffff,
    0xffffffffffffff,
    0xffffffffffffff,
    0xfffffffffffffe,
    0xffffffffffffff,
    0xffffffffffffff,
    0xffffffffffffff,
]);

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

    fn add(&self, rhs: &Self) -> Fe {
        let mut out = [0u64; 8];
        let mut carry = 0u64;
        for i in 0..8 {
            let v = self.0[i] + rhs.0[i] + carry;
            out[i] = v & MASK56;
            carry = v >> 56;
        }
        // Carry out of bit 448: carry * 2^448 ≡ carry * (2^224 + 1)
        Self::fold_carry(out, carry as u128)
    }

    fn sub(&self, rhs: &Self) -> Fe {
        let mut tmp = [0i128; 8];
        let mut carry = 0i128;
        for i in 0..8 {
            let v = (TWO_P[i] as i128) + (self.0[i] as i128) - (rhs.0[i] as i128) + carry;
            tmp[i] = v & (MASK56 as i128);
            carry = v >> 56;
        }
        // `2p + self - rhs` is in [0, 3p), so final carry >= 0.
        let out = tmp.map(|x| x as u64);
        Self::fold_carry(out, carry as u128)
    }

    fn neg(&self) -> Fe {
        Fe::ZERO.sub(self)
    }

    fn fold_carry(mut out: [u64; 8], mut carry: u128) -> Fe {
        for _ in 0..2 {
            if carry == 0 {
                break;
            }
            let c0 = carry;
            carry = 0;
            for i in 0..8 {
                let extra = if i == 0 || i == 4 { c0 } else { 0 };
                let v = (out[i] as u128) + extra + carry;
                out[i] = (v as u64) & MASK56;
                carry = v >> 56;
            }
        }
        // At most 1 carry bit remains if limbs 4..7 wrapped.
        if carry != 0 {
            let c0 = carry;
            carry = 0;
            for i in 0..8 {
                let extra = if i == 0 || i == 4 { c0 } else { 0 };
                let v = (out[i] as u128) + extra + carry;
                out[i] = (v as u64) & MASK56;
                carry = v >> 56;
            }
        }
        Fe(out)
    }

    fn mul(&self, rhs: &Self) -> Fe {
        let mut c = [0u128; 16];
        for i in 0..8 {
            let ai = self.0[i] as u128;
            for j in 0..8 {
                c[i + j] += ai * (rhs.0[j] as u128);
            }
        }
        for k in (12..16).rev() {
            c[k - 8] += c[k];
            c[k - 4] += c[k];
        }
        for k in (8..12).rev() {
            c[k - 8] += c[k];
            c[k - 4] += c[k];
        }
        let mut out = [0u64; 8];
        let mut carry = 0u128;
        for i in 0..8 {
            let v = c[i] + carry;
            out[i] = (v as u64) & MASK56;
            carry = v >> 56;
        }
        Self::fold_carry(out, carry)
    }

    fn mul_small(&self, s: u64) -> Fe {
        let mut out = [0u64; 8];
        let mut carry = 0u128;
        let s = s as u128;
        for i in 0..8 {
            let v = (self.0[i] as u128) * s + carry;
            out[i] = (v as u64) & MASK56;
            carry = v >> 56;
        }
        Self::fold_carry(out, carry)
    }

    #[inline]
    fn sq(&self) -> Fe {
        let mut c = [0u128; 16];
        for i in 0..8 {
            let ai = self.0[i] as u128;
            c[2 * i] += ai * ai;
            let ai2 = ai << 1;
            for j in (i + 1)..8 {
                c[i + j] += ai2 * (self.0[j] as u128);
            }
        }
        for k in (12..16).rev() {
            c[k - 8] += c[k];
            c[k - 4] += c[k];
        }
        for k in (8..12).rev() {
            c[k - 8] += c[k];
            c[k - 4] += c[k];
        }
        let mut out = [0u64; 8];
        let mut carry = 0u128;
        for i in 0..8 {
            let v = c[i] + carry;
            out[i] = (v as u64) & MASK56;
            carry = v >> 56;
        }
        Self::fold_carry(out, carry)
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

    /// Square root candidate self^((p + 1) / 4) = self^(2^446 - 2^222).
    fn sqrt(&self) -> Fe {
        // (p + 1) / 4 = (2^224 - 1) * 2^222
        let (_, x223) = self.pow_222_m1();
        let x224 = x223.sq().mul(self);
        x224.sqn(222)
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
    let mut base = [0u8; 56];
    base[0] = 5;
    Ok(x448(&secret, &base).to_vec())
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
        let e = ED448_D.mul(&c).mul(&d);
        let f = b.sub(&e);
        let g = b.add(&e);
        let h = self.x.add(&self.y).mul(&other.x.add(&other.y));
        Point {
            x: a.mul(&f).mul(&h.sub(&c).sub(&d)),
            y: a.mul(&g).mul(&d.sub(&c)),
            z: f.mul(&g),
        }
    }

    fn neg(&self) -> Point {
        Point { x: self.x.neg(), y: self.y, z: self.z }
    }

    /// Public-scalar multiplication (used by Ed448 verify) via 5-bit wNAF.
    fn scalar_mul(&self, scalar_le: &[u8; 57]) -> Point {
        let p2 = self.double();
        let mut table = [Point::IDENTITY; 8];
        table[0] = *self;
        for i in 1..8 {
            table[i] = table[i - 1].add(&p2);
        }

        // Convert 57-byte little-endian scalar to 5-bit wNAF digits in [-15, 15].
        let mut naf = [0i8; 457];
        let mut window = (scalar_le[0] as u32)
            | ((scalar_le[1] as u32) << 8)
            | ((scalar_le[2] as u32) << 16)
            | ((scalar_le[3] as u32) << 24);
        let mut next_bit = 32usize;
        let mut i = 0usize;
        while i < 457 {
            if (window & 1) != 0 {
                let mut d = (window & 31) as i32;
                if d >= 16 {
                    d -= 32;
                    window = (window as i32 - d) as u32;
                } else {
                    window -= d as u32;
                }
                naf[i] = d as i8;
            }
            window >>= 1;
            let bit = if next_bit < 456 {
                ((scalar_le[next_bit / 8] >> (next_bit % 8)) & 1) as u32
            } else {
                0
            };
            window |= bit << 31;
            next_bit += 1;
            i += 1;
        }

        let Some(top) = naf.iter().rposition(|&d| d != 0) else {
            return Point::IDENTITY;
        };
        let d_top = naf[top];
        let mut acc = if d_top > 0 { table[(d_top as usize - 1) / 2] } else { table[((-d_top) as usize - 1) / 2].neg() };
        for &d in naf[..top].iter().rev() {
            acc = acc.double();
            if d > 0 {
                acc = acc.add(&table[(d as usize - 1) / 2]);
            } else if d < 0 {
                acc = acc.add(&table[((-d) as usize - 1) / 2].neg());
            }
        }
        acc
    }

    fn base_scalar_mul(scalar_le: &[u8; 57]) -> Point {
        static BASE_TABLE: OnceLock<Box<[[Point; 15]; 114]>> = OnceLock::new();
        let table = BASE_TABLE.get_or_init(|| {
            let mut tbl = Box::new([[Point::IDENTITY; 15]; 114]);
            let mut base = Point::BASE;
            for nibble_idx in 0..114 {
                tbl[nibble_idx][0] = base;
                for j in 1..15 {
                    tbl[nibble_idx][j] = if (j + 1) % 2 == 0 {
                        tbl[nibble_idx][(j + 1) / 2 - 1].double()
                    } else {
                        tbl[nibble_idx][j - 1].add(&base)
                    };
                }
                base = tbl[nibble_idx][7].double(); // 16 * base
            }
            tbl
        });
        let mut acc = Point::IDENTITY;
        for (i, &byte) in scalar_le.iter().enumerate() {
            let lo = (byte & 0x0f) as usize;
            if lo != 0 {
                acc = acc.add(&table[i * 2][lo - 1]);
            }
            let hi = (byte >> 4) as usize;
            if hi != 0 {
                acc = acc.add(&table[i * 2 + 1][hi - 1]);
            }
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
        // Check y < p canonically:
        if !y.eq(&y) {
            return None;
        }
        // Check y < p directly (since Fe::from_bytes might produce y >= p if >= 2^448 - 2^224 - 1):
        let y_can = y.canonical();
        if y.0 != y_can.0 {
            return None;
        }
        let y2 = y_can.sq();
        let u = y2.sub(&Fe::ONE);
        let v = ED448_D.mul(&y2).sub(&Fe::ONE);
        let mut x = u.mul(&v.inv()).sqrt();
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

const fn make_ed448_order() -> NonZero<U1024> {
    let mut le = [0u8; 128];
    let mut i = 0;
    while i < 57 {
        le[i] = ED448_L_LE[i];
        i += 1;
    }
    NonZero::<U1024>::new_unwrap(U1024::from_le_slice(&le))
}

const ED448_L_NZ: NonZero<U1024> = make_ed448_order();

fn le_to_scalar_mod_l(bytes: &[u8]) -> [u8; 57] {
    let mut le = [0u8; 128];
    le[..bytes.len()].copy_from_slice(bytes);
    let x = U1024::from_le_slice(&le);
    let r = x.rem(&ED448_L_NZ);
    let r_le = r.to_le_bytes();
    let mut out = [0u8; 57];
    out.copy_from_slice(&r_le[..57]);
    out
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

    // Compute S = (r + k * s) mod L.
    let to_u1024 = |le: &[u8; 57]| {
        let mut buf = [0u8; 128];
        buf[..57].copy_from_slice(le);
        U1024::from_le_slice(&buf)
    };
    let r_int = to_u1024(&r_bytes);
    let k_int = to_u1024(&k_bytes);
    let s_int = to_u1024(&key.s_bytes);
    // Product of two < 448-bit numbers fits in 896 bits (< 1024 bits).
    let ks = k_int.wrapping_mul(&s_int);
    let sum = r_int.wrapping_add(&ks);
    let s_out = sum.rem(&ED448_L_NZ).to_le_bytes();

    let mut sig = Vec::with_capacity(114);
    sig.extend_from_slice(&r_point);
    sig.extend_from_slice(&s_out[..57]);
    Ok(sig)
}

#[cfg(test)]
pub(super) fn ed448_sign(seed: &[u8], data: &[u8], context: &[u8]) -> JsResult<Vec<u8>> {
    ed448_sign_cached(&ed448_expand_signing(seed)?, data, context)
}

pub(super) struct Ed448VerifyingKey {
    public: [u8; 57],
    point: Option<Point>,
}

pub(super) fn ed448_parse_verifying(public: &[u8]) -> JsResult<Ed448VerifyingKey> {
    let public: [u8; 57] = public.try_into().map_err(|_| data_error("Invalid Ed448 public key"))?;
    // Reject small-order public key (cofactor h = 4).
    let point = Point::decode(&public).filter(|p| !p.double().double().is_identity());
    Ok(Ed448VerifyingKey { public, point })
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
    let Some(a_point) = key.point else {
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
    let rhs = r_point.add(&a_point.scalar_mul(&k_bytes));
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
