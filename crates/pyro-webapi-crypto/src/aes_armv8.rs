//! Runtime-detected ARMv8 hardware AES (`vaeseq_u8`/`vaesmcq_u8`) and PMULL GHASH (`vmull_p64`).
//!
//! `aes 0.8` and `ghash 0.5`/`polyval 0.6` default to pure-software `fixslice`/`soft64` on
//! `aarch64` unless `--cfg aes_armv8` / `--cfg polyval_armv8` are passed in `RUSTFLAGS`.
//! This module provides zero-config runtime-detected ARMv8 AES and 4-block aggregated PMULL GHASH.

#![cfg(target_arch = "aarch64")]

use core::arch::aarch64::*;
use core::arch::asm;

// ----- ARMv8 AES -------------------------------------------------------------

#[inline]
#[target_feature(enable = "aes")]
unsafe fn aese(mut data: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
    unsafe {
        asm!(
            "aese {d:v}.16b, {k:v}.16b",
            d = inout(vreg) data,
            k = in(vreg) key,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    data
}

#[inline]
#[target_feature(enable = "aes")]
unsafe fn aesd(mut data: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
    unsafe {
        asm!(
            "aesd {d:v}.16b, {k:v}.16b",
            d = inout(vreg) data,
            k = in(vreg) key,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    data
}

#[inline]
#[target_feature(enable = "aes")]
unsafe fn aese_mc(mut data: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
    unsafe {
        asm!(
            "aese {d:v}.16b, {k:v}.16b",
            "aesmc {d:v}.16b, {d:v}.16b",
            d = inout(vreg) data,
            k = in(vreg) key,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    data
}

#[inline]
#[target_feature(enable = "aes")]
unsafe fn aesd_imc(mut data: uint8x16_t, key: uint8x16_t) -> uint8x16_t {
    unsafe {
        asm!(
            "aesd {d:v}.16b, {k:v}.16b",
            "aesimc {d:v}.16b, {d:v}.16b",
            d = inout(vreg) data,
            k = in(vreg) key,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    data
}

#[inline]
#[target_feature(enable = "aes")]
unsafe fn aesimc(mut data: uint8x16_t) -> uint8x16_t {
    unsafe {
        asm!(
            "aesimc {d:v}.16b, {d:v}.16b",
            d = inout(vreg) data,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    data
}

#[inline]
#[target_feature(enable = "aes")]
unsafe fn sub_word(input: u32) -> u32 {
    unsafe {
        let v = vreinterpretq_u8_u32(vdupq_n_u32(input));
        let sub = aese(v, vdupq_n_u8(0));
        vgetq_lane_u32::<0>(vreinterpretq_u32_u8(sub))
    }
}

const RCON: [u32; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

pub(super) struct Armv8Aes {
    /// Encryption round keys (only first `rounds + 1` entries are valid; max 15 for AES-256).
    enc: [uint8x16_t; 15],
    /// Decryption round keys (Equivalent Inverse Cipher, only first `rounds + 1` valid).
    dec: [uint8x16_t; 15],
    /// 10 (AES-128), 12 (AES-192), or 14 (AES-256).
    rounds: usize,
}

impl Drop for Armv8Aes {
    fn drop(&mut self) {
        // Zeroize expanded key material on drop.
        unsafe {
            let enc_bytes = core::slice::from_raw_parts_mut(
                self.enc.as_mut_ptr() as *mut u8,
                core::mem::size_of_val(&self.enc),
            );
            let dec_bytes = core::slice::from_raw_parts_mut(
                self.dec.as_mut_ptr() as *mut u8,
                core::mem::size_of_val(&self.dec),
            );
            for b in enc_bytes.iter_mut().chain(dec_bytes.iter_mut()) {
                core::ptr::write_volatile(b, 0);
            }
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl Armv8Aes {
    #[inline]
    pub(super) fn is_available() -> bool {
        std::arch::is_aarch64_feature_detected!("aes")
    }

    /// SAFETY: caller must verify `Self::is_available()` and `key.len()` in `{16, 24, 32}`.
    #[target_feature(enable = "aes")]
    pub(super) unsafe fn new(key: &[u8]) -> Self {
        let (nk, rounds) = match key.len() {
            16 => (4usize, 10usize),
            24 => (6, 12),
            32 => (8, 14),
            _ => unreachable!(),
        };
        let n_keys = rounds + 1;
        let mut cols = [0u32; 60];
        for (i, chunk) in key.chunks_exact(4).enumerate() {
            cols[i] = u32::from_ne_bytes(chunk.try_into().expect("4 bytes"));
        }
        for i in nk..(n_keys * 4) {
            let mut w = cols[i - 1];
            if i % nk == 0 {
                w = unsafe { sub_word(w) }.rotate_right(8) ^ RCON[i / nk - 1];
            } else if nk > 6 && i % nk == 4 {
                w = unsafe { sub_word(w) };
            }
            cols[i] = cols[i - nk] ^ w;
        }
        let mut enc = [vdupq_n_u8(0); 15];
        for r in 0..n_keys {
            enc[r] = unsafe { vreinterpretq_u8_u32(vld1q_u32(cols.as_ptr().add(r * 4))) };
        }
        // Scrub stack key schedule copy.
        for c in &mut cols {
            unsafe { core::ptr::write_volatile(c, 0) };
        }

        let mut dec = [vdupq_n_u8(0); 15];
        dec[0] = enc[rounds];
        for r in 1..rounds {
            dec[r] = unsafe { aesimc(enc[rounds - r]) };
        }
        dec[rounds] = enc[0];

        Self { enc, dec, rounds }
    }

    #[inline]
    #[target_feature(enable = "aes")]
    unsafe fn enc1_vec(&self, mut s: uint8x16_t) -> uint8x16_t {
        unsafe {
            let rounds = self.rounds;
            for r in 0..(rounds - 1) {
                s = aese_mc(s, *self.enc.get_unchecked(r));
            }
            s = aese(s, *self.enc.get_unchecked(rounds - 1));
            veorq_u8(s, *self.enc.get_unchecked(rounds))
        }
    }

    #[inline]
    #[target_feature(enable = "aes")]
    unsafe fn dec1_vec(&self, mut s: uint8x16_t) -> uint8x16_t {
        unsafe {
            let rounds = self.rounds;
            for r in 0..(rounds - 1) {
                s = aesd_imc(s, *self.dec.get_unchecked(r));
            }
            s = aesd(s, *self.dec.get_unchecked(rounds - 1));
            veorq_u8(s, *self.dec.get_unchecked(rounds))
        }
    }

    #[target_feature(enable = "aes")]
    pub(super) unsafe fn encrypt_block(&self, block: &mut [u8; 16]) {
        unsafe {
            let s = vld1q_u8(block.as_ptr());
            vst1q_u8(block.as_mut_ptr(), self.enc1_vec(s));
        }
    }

    #[target_feature(enable = "aes")]
    pub(super) unsafe fn decrypt_block(&self, block: &mut [u8; 16]) {
        unsafe {
            let s = vld1q_u8(block.as_ptr());
            vst1q_u8(block.as_mut_ptr(), self.dec1_vec(s));
        }
    }

    #[target_feature(enable = "aes")]
    pub(super) unsafe fn encrypt_blocks(&self, blocks: &mut [aes::Block]) {
        unsafe {
            let rounds = self.rounds;
            let mut ptr = blocks.as_mut_ptr() as *mut u8;
            let mut rem = blocks.len();
            while rem >= 8 {
                let mut s0 = vld1q_u8(ptr);
                let mut s1 = vld1q_u8(ptr.add(16));
                let mut s2 = vld1q_u8(ptr.add(32));
                let mut s3 = vld1q_u8(ptr.add(48));
                let mut s4 = vld1q_u8(ptr.add(64));
                let mut s5 = vld1q_u8(ptr.add(80));
                let mut s6 = vld1q_u8(ptr.add(96));
                let mut s7 = vld1q_u8(ptr.add(112));
                for r in 0..(rounds - 1) {
                    let k = *self.enc.get_unchecked(r);
                    s0 = aese_mc(s0, k);
                    s1 = aese_mc(s1, k);
                    s2 = aese_mc(s2, k);
                    s3 = aese_mc(s3, k);
                    s4 = aese_mc(s4, k);
                    s5 = aese_mc(s5, k);
                    s6 = aese_mc(s6, k);
                    s7 = aese_mc(s7, k);
                }
                let kl1 = *self.enc.get_unchecked(rounds - 1);
                let kl2 = *self.enc.get_unchecked(rounds);
                vst1q_u8(ptr, veorq_u8(aese(s0, kl1), kl2));
                vst1q_u8(ptr.add(16), veorq_u8(aese(s1, kl1), kl2));
                vst1q_u8(ptr.add(32), veorq_u8(aese(s2, kl1), kl2));
                vst1q_u8(ptr.add(48), veorq_u8(aese(s3, kl1), kl2));
                vst1q_u8(ptr.add(64), veorq_u8(aese(s4, kl1), kl2));
                vst1q_u8(ptr.add(80), veorq_u8(aese(s5, kl1), kl2));
                vst1q_u8(ptr.add(96), veorq_u8(aese(s6, kl1), kl2));
                vst1q_u8(ptr.add(112), veorq_u8(aese(s7, kl1), kl2));
                ptr = ptr.add(128);
                rem -= 8;
            }
            while rem >= 4 {
                let mut s0 = vld1q_u8(ptr);
                let mut s1 = vld1q_u8(ptr.add(16));
                let mut s2 = vld1q_u8(ptr.add(32));
                let mut s3 = vld1q_u8(ptr.add(48));
                for r in 0..(rounds - 1) {
                    let k = *self.enc.get_unchecked(r);
                    s0 = aese_mc(s0, k);
                    s1 = aese_mc(s1, k);
                    s2 = aese_mc(s2, k);
                    s3 = aese_mc(s3, k);
                }
                let kl1 = *self.enc.get_unchecked(rounds - 1);
                let kl2 = *self.enc.get_unchecked(rounds);
                vst1q_u8(ptr, veorq_u8(aese(s0, kl1), kl2));
                vst1q_u8(ptr.add(16), veorq_u8(aese(s1, kl1), kl2));
                vst1q_u8(ptr.add(32), veorq_u8(aese(s2, kl1), kl2));
                vst1q_u8(ptr.add(48), veorq_u8(aese(s3, kl1), kl2));
                ptr = ptr.add(64);
                rem -= 4;
            }
            while rem > 0 {
                let s = vld1q_u8(ptr);
                vst1q_u8(ptr, self.enc1_vec(s));
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    #[target_feature(enable = "aes")]
    pub(super) unsafe fn decrypt_blocks(&self, blocks: &mut [aes::Block]) {
        unsafe {
            let rounds = self.rounds;
            let mut ptr = blocks.as_mut_ptr() as *mut u8;
            let mut rem = blocks.len();
            while rem >= 8 {
                let mut s0 = vld1q_u8(ptr);
                let mut s1 = vld1q_u8(ptr.add(16));
                let mut s2 = vld1q_u8(ptr.add(32));
                let mut s3 = vld1q_u8(ptr.add(48));
                let mut s4 = vld1q_u8(ptr.add(64));
                let mut s5 = vld1q_u8(ptr.add(80));
                let mut s6 = vld1q_u8(ptr.add(96));
                let mut s7 = vld1q_u8(ptr.add(112));
                for r in 0..(rounds - 1) {
                    let k = *self.dec.get_unchecked(r);
                    s0 = aesd_imc(s0, k);
                    s1 = aesd_imc(s1, k);
                    s2 = aesd_imc(s2, k);
                    s3 = aesd_imc(s3, k);
                    s4 = aesd_imc(s4, k);
                    s5 = aesd_imc(s5, k);
                    s6 = aesd_imc(s6, k);
                    s7 = aesd_imc(s7, k);
                }
                let kl1 = *self.dec.get_unchecked(rounds - 1);
                let kl2 = *self.dec.get_unchecked(rounds);
                vst1q_u8(ptr, veorq_u8(aesd(s0, kl1), kl2));
                vst1q_u8(ptr.add(16), veorq_u8(aesd(s1, kl1), kl2));
                vst1q_u8(ptr.add(32), veorq_u8(aesd(s2, kl1), kl2));
                vst1q_u8(ptr.add(48), veorq_u8(aesd(s3, kl1), kl2));
                vst1q_u8(ptr.add(64), veorq_u8(aesd(s4, kl1), kl2));
                vst1q_u8(ptr.add(80), veorq_u8(aesd(s5, kl1), kl2));
                vst1q_u8(ptr.add(96), veorq_u8(aesd(s6, kl1), kl2));
                vst1q_u8(ptr.add(112), veorq_u8(aesd(s7, kl1), kl2));
                ptr = ptr.add(128);
                rem -= 8;
            }
            while rem >= 4 {
                let mut s0 = vld1q_u8(ptr);
                let mut s1 = vld1q_u8(ptr.add(16));
                let mut s2 = vld1q_u8(ptr.add(32));
                let mut s3 = vld1q_u8(ptr.add(48));
                for r in 0..(rounds - 1) {
                    let k = *self.dec.get_unchecked(r);
                    s0 = aesd_imc(s0, k);
                    s1 = aesd_imc(s1, k);
                    s2 = aesd_imc(s2, k);
                    s3 = aesd_imc(s3, k);
                }
                let kl1 = *self.dec.get_unchecked(rounds - 1);
                let kl2 = *self.dec.get_unchecked(rounds);
                vst1q_u8(ptr, veorq_u8(aesd(s0, kl1), kl2));
                vst1q_u8(ptr.add(16), veorq_u8(aesd(s1, kl1), kl2));
                vst1q_u8(ptr.add(32), veorq_u8(aesd(s2, kl1), kl2));
                vst1q_u8(ptr.add(48), veorq_u8(aesd(s3, kl1), kl2));
                ptr = ptr.add(64);
                rem -= 4;
            }
            while rem > 0 {
                let s = vld1q_u8(ptr);
                vst1q_u8(ptr, self.dec1_vec(s));
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    /// Fused AES-CBC encrypt in-place over `data` (length must be a multiple of 16).
    #[target_feature(enable = "aes")]
    pub(super) unsafe fn cbc_encrypt_in_place(&self, iv: [u8; 16], data: &mut [u8]) {
        unsafe {
            let mut chain = vld1q_u8(iv.as_ptr());
            let mut ptr = data.as_mut_ptr();
            let mut rem = data.len() / 16;
            while rem > 0 {
                let pt = vld1q_u8(ptr);
                chain = self.enc1_vec(veorq_u8(pt, chain));
                vst1q_u8(ptr, chain);
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    /// Fused 8-block pipelined AES-CBC decrypt from `src` into `dst` (both len multiples of 16).
    #[target_feature(enable = "aes")]
    pub(super) unsafe fn cbc_decrypt(&self, iv: [u8; 16], src: &[u8], dst: &mut [u8]) {
        unsafe {
            let rounds = self.rounds;
            let mut chain = vld1q_u8(iv.as_ptr());
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr();
            let mut rem = src.len() / 16;
            while rem >= 8 {
                let c0 = vld1q_u8(sp);
                let c1 = vld1q_u8(sp.add(16));
                let c2 = vld1q_u8(sp.add(32));
                let c3 = vld1q_u8(sp.add(48));
                let c4 = vld1q_u8(sp.add(64));
                let c5 = vld1q_u8(sp.add(80));
                let c6 = vld1q_u8(sp.add(96));
                let c7 = vld1q_u8(sp.add(112));
                let (mut s0, mut s1, mut s2, mut s3) = (c0, c1, c2, c3);
                let (mut s4, mut s5, mut s6, mut s7) = (c4, c5, c6, c7);
                for r in 0..(rounds - 1) {
                    let k = *self.dec.get_unchecked(r);
                    s0 = aesd_imc(s0, k);
                    s1 = aesd_imc(s1, k);
                    s2 = aesd_imc(s2, k);
                    s3 = aesd_imc(s3, k);
                    s4 = aesd_imc(s4, k);
                    s5 = aesd_imc(s5, k);
                    s6 = aesd_imc(s6, k);
                    s7 = aesd_imc(s7, k);
                }
                let kl1 = *self.dec.get_unchecked(rounds - 1);
                let kl2 = *self.dec.get_unchecked(rounds);
                vst1q_u8(dp, veorq_u8(veorq_u8(aesd(s0, kl1), kl2), chain));
                vst1q_u8(dp.add(16), veorq_u8(veorq_u8(aesd(s1, kl1), kl2), c0));
                vst1q_u8(dp.add(32), veorq_u8(veorq_u8(aesd(s2, kl1), kl2), c1));
                vst1q_u8(dp.add(48), veorq_u8(veorq_u8(aesd(s3, kl1), kl2), c2));
                vst1q_u8(dp.add(64), veorq_u8(veorq_u8(aesd(s4, kl1), kl2), c3));
                vst1q_u8(dp.add(80), veorq_u8(veorq_u8(aesd(s5, kl1), kl2), c4));
                vst1q_u8(dp.add(96), veorq_u8(veorq_u8(aesd(s6, kl1), kl2), c5));
                vst1q_u8(dp.add(112), veorq_u8(veorq_u8(aesd(s7, kl1), kl2), c6));
                chain = c7;
                sp = sp.add(128);
                dp = dp.add(128);
                rem -= 8;
            }
            while rem > 0 {
                let c = vld1q_u8(sp);
                let pt = veorq_u8(self.dec1_vec(c), chain);
                vst1q_u8(dp, pt);
                chain = c;
                sp = sp.add(16);
                dp = dp.add(16);
                rem -= 1;
            }
        }
    }
}

// ----- ARMv8 PMULL GHASH (4-block Karatsuba aggregated over POLYVAL) ---------

#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn bswap128(v: uint8x16_t) -> uint8x16_t {
    let rev = vrev64q_u8(v);
    vextq_u8::<8>(rev, rev)
}

#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn pmull_lo(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
    let a64 = vgetq_lane_u64::<0>(vreinterpretq_u64_u8(a));
    let b64 = vgetq_lane_u64::<0>(vreinterpretq_u64_u8(b));
    vreinterpretq_u8_p128(vmull_p64(a64, b64))
}

#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn pmull_hi(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
    let a64 = vgetq_lane_u64::<1>(vreinterpretq_u64_u8(a));
    let b64 = vgetq_lane_u64::<1>(vreinterpretq_u64_u8(b));
    vreinterpretq_u8_p128(vmull_p64(a64, b64))
}

/// Montgomery reduction of 256-bit product `(x23, x01)` modulo POLYVAL polynomial
/// `x^128 + x^127 + x^126 + x^121 + 1`.
#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn polyval_reduce(x23: uint8x16_t, x01: uint8x16_t) -> uint8x16_t {
    unsafe {
        const POLY: u128 = (1 << 127) | (1 << 126) | (1 << 121) | (1 << 63) | (1 << 62) | (1 << 57);
        let poly = vreinterpretq_u8_p128(POLY);
        let a = pmull_lo(x01, poly);
        let b = veorq_u8(x01, vextq_u8::<8>(a, a));
        let c = pmull_hi(b, poly);
        veorq_u8(x23, veorq_u8(c, b))
    }
}

/// Karatsuba combine `(h, m, l)` where `h = x.hi*y.hi`, `l = x.lo*y.lo`, `m = (x.hi^x.lo)*(y.hi^y.lo)`
/// into reduced 128-bit POLYVAL product.
#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn karatsuba_finish(h: uint8x16_t, m: uint8x16_t, l: uint8x16_t) -> uint8x16_t {
    unsafe {
        let t0 = veorq_u8(m, vextq_u8::<8>(l, h));
        let t1 = veorq_u8(h, l);
        let t = veorq_u8(t0, t1);
        let x01 = vextq_u8::<8>(vextq_u8::<8>(l, l), t);
        let x23 = vextq_u8::<8>(t, vextq_u8::<8>(h, h));
        polyval_reduce(x23, x01)
    }
}

#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn polyval_mul(x: uint8x16_t, y: uint8x16_t) -> uint8x16_t {
    unsafe {
        let xm = veorq_u8(x, vextq_u8::<8>(x, x));
        let ym = veorq_u8(y, vextq_u8::<8>(y, y));
        let m = pmull_lo(xm, ym);
        let h = pmull_hi(x, y);
        let l = pmull_lo(x, y);
        karatsuba_finish(h, m, l)
    }
}

/// `mulx` in POLYVAL field: converts byte-reversed GHASH `H` to POLYVAL key `H * x^-128` -> `H_pv = mulx(rev(H))`.
fn polyval_mulx(h: [u8; 16]) -> [u8; 16] {
    let mut v = u128::from_le_bytes(h);
    let carry = v >> 127;
    v <<= 1;
    if carry != 0 {
        // POLYVAL polynomial x^128 + x^127 + x^126 + x^121 + 1
        v ^= (1u128 << 127) | (1u128 << 126) | (1u128 << 121) | 1;
    }
    v.to_le_bytes()
}

/// Cached GHASH key powers `H^1 .. H^4` in POLYVAL representation for 4-block aggregated PMULL GHASH.
pub(super) struct PmullGhashKey {
    /// `[H^1, H^2, H^3, H^4]` in POLYVAL domain.
    h_pow: [uint8x16_t; 4],
    /// Pre-XORed `(hi ^ lo)` halves for Karatsuba middle product.
    h_mid: [uint8x16_t; 4],
}

impl PmullGhashKey {
    #[inline]
    pub(super) fn is_available() -> bool {
        // On aarch64, FEAT_PMULL is coupled with FEAT_AES ("aes" target feature enables pmull in LLVM/rustc).
        std::arch::is_aarch64_feature_detected!("aes")
    }

    #[target_feature(enable = "neon,aes")]
    pub(super) unsafe fn new(h_ghash: &[u8; 16]) -> Self {
        unsafe {
            let mut h_rev = *h_ghash;
            h_rev.reverse();
            let h1_bytes = polyval_mulx(h_rev);
            let h1 = vld1q_u8(h1_bytes.as_ptr());
            let h2 = polyval_mul(h1, h1);
            let h3 = polyval_mul(h2, h1);
            let h4 = polyval_mul(h2, h2);
            let h_pow = [h1, h2, h3, h4];
            let h_mid = [
                veorq_u8(h1, vextq_u8::<8>(h1, h1)),
                veorq_u8(h2, vextq_u8::<8>(h2, h2)),
                veorq_u8(h3, vextq_u8::<8>(h3, h3)),
                veorq_u8(h4, vextq_u8::<8>(h4, h4)),
            ];
            Self { h_pow, h_mid }
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn update_blocks(&self, mut y: uint8x16_t, data: &[u8]) -> uint8x16_t {
        unsafe {
            let mut ptr = data.as_ptr();
            let mut rem = data.len();
            while rem >= 64 {
                let x0 = veorq_u8(y, bswap128(vld1q_u8(ptr)));
                let x1 = bswap128(vld1q_u8(ptr.add(16)));
                let x2 = bswap128(vld1q_u8(ptr.add(32)));
                let x3 = bswap128(vld1q_u8(ptr.add(48)));

                let x0m = veorq_u8(x0, vextq_u8::<8>(x0, x0));
                let x1m = veorq_u8(x1, vextq_u8::<8>(x1, x1));
                let x2m = veorq_u8(x2, vextq_u8::<8>(x2, x2));
                let x3m = veorq_u8(x3, vextq_u8::<8>(x3, x3));

                // Aggregate 4 blocks: y_new = x0*H^4 ^ x1*H^3 ^ x2*H^2 ^ x3*H^1
                let mut h = pmull_hi(x0, self.h_pow[3]);
                let mut l = pmull_lo(x0, self.h_pow[3]);
                let mut m = pmull_lo(x0m, self.h_mid[3]);

                h = veorq_u8(h, pmull_hi(x1, self.h_pow[2]));
                l = veorq_u8(l, pmull_lo(x1, self.h_pow[2]));
                m = veorq_u8(m, pmull_lo(x1m, self.h_mid[2]));

                h = veorq_u8(h, pmull_hi(x2, self.h_pow[1]));
                l = veorq_u8(l, pmull_lo(x2, self.h_pow[1]));
                m = veorq_u8(m, pmull_lo(x2m, self.h_mid[1]));

                h = veorq_u8(h, pmull_hi(x3, self.h_pow[0]));
                l = veorq_u8(l, pmull_lo(x3, self.h_pow[0]));
                m = veorq_u8(m, pmull_lo(x3m, self.h_mid[0]));

                y = karatsuba_finish(h, m, l);
                ptr = ptr.add(64);
                rem -= 64;
            }
            while rem >= 16 {
                let x = veorq_u8(y, bswap128(vld1q_u8(ptr)));
                let xm = veorq_u8(x, vextq_u8::<8>(x, x));
                y = karatsuba_finish(
                    pmull_hi(x, self.h_pow[0]),
                    pmull_lo(xm, self.h_mid[0]),
                    pmull_lo(x, self.h_pow[0]),
                );
                ptr = ptr.add(16);
                rem -= 16;
            }
            if rem > 0 {
                let mut padded = [0u8; 16];
                core::ptr::copy_nonoverlapping(ptr, padded.as_mut_ptr(), rem);
                let x = veorq_u8(y, bswap128(vld1q_u8(padded.as_ptr())));
                let xm = veorq_u8(x, vextq_u8::<8>(x, x));
                y = karatsuba_finish(
                    pmull_hi(x, self.h_pow[0]),
                    pmull_lo(xm, self.h_mid[0]),
                    pmull_lo(x, self.h_pow[0]),
                );
            }
            y
        }
    }

    #[target_feature(enable = "neon,aes")]
    pub(super) unsafe fn ghash(&self, aad: &[u8], data: &[u8]) -> [u8; 16] {
        unsafe {
            let mut y = vdupq_n_u8(0);
            y = self.update_blocks(y, aad);
            y = self.update_blocks(y, data);
            let mut lengths = [0u8; 16];
            lengths[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
            lengths[8..].copy_from_slice(&((data.len() as u64) * 8).to_be_bytes());
            y = self.update_blocks(y, &lengths);
            let mut out = [0u8; 16];
            vst1q_u8(out.as_mut_ptr(), bswap128(y));
            out
        }
    }
}
