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

    /// Fused 8-block pipelined AES-CTR XOR from `src` into `dst` (same length) for standard 32/64/128-bit
    /// counter widths (when counter won't wrap within `length` bits or handled by `mask`).
    #[target_feature(enable = "aes")]
    pub(super) unsafe fn ctr_xor(&self, mut value: u128, mask: u128, src: &[u8], dst: &mut [u8]) {
        unsafe {
            let rounds = self.rounds;
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr();
            let mut rem = src.len();
            let fixed = value & !mask;
            while rem >= 128 {
                let b0 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b1 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b2 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b3 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b4 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b5 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b6 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let b7 = value.to_be_bytes(); value = fixed | (value.wrapping_add(1) & mask);
                let mut s0 = vld1q_u8(b0.as_ptr());
                let mut s1 = vld1q_u8(b1.as_ptr());
                let mut s2 = vld1q_u8(b2.as_ptr());
                let mut s3 = vld1q_u8(b3.as_ptr());
                let mut s4 = vld1q_u8(b4.as_ptr());
                let mut s5 = vld1q_u8(b5.as_ptr());
                let mut s6 = vld1q_u8(b6.as_ptr());
                let mut s7 = vld1q_u8(b7.as_ptr());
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
                vst1q_u8(dp, veorq_u8(veorq_u8(aese(s0, kl1), kl2), vld1q_u8(sp)));
                vst1q_u8(dp.add(16), veorq_u8(veorq_u8(aese(s1, kl1), kl2), vld1q_u8(sp.add(16))));
                vst1q_u8(dp.add(32), veorq_u8(veorq_u8(aese(s2, kl1), kl2), vld1q_u8(sp.add(32))));
                vst1q_u8(dp.add(48), veorq_u8(veorq_u8(aese(s3, kl1), kl2), vld1q_u8(sp.add(48))));
                vst1q_u8(dp.add(64), veorq_u8(veorq_u8(aese(s4, kl1), kl2), vld1q_u8(sp.add(64))));
                vst1q_u8(dp.add(80), veorq_u8(veorq_u8(aese(s5, kl1), kl2), vld1q_u8(sp.add(80))));
                vst1q_u8(dp.add(96), veorq_u8(veorq_u8(aese(s6, kl1), kl2), vld1q_u8(sp.add(96))));
                vst1q_u8(dp.add(112), veorq_u8(veorq_u8(aese(s7, kl1), kl2), vld1q_u8(sp.add(112))));
                sp = sp.add(128);
                dp = dp.add(128);
                rem -= 128;
            }
            while rem >= 16 {
                let b = value.to_be_bytes();
                value = fixed | (value.wrapping_add(1) & mask);
                let ks = self.enc1_vec(vld1q_u8(b.as_ptr()));
                vst1q_u8(dp, veorq_u8(ks, vld1q_u8(sp)));
                sp = sp.add(16);
                dp = dp.add(16);
                rem -= 16;
            }
            if rem > 0 {
                let b = value.to_be_bytes();
                let mut ks = [0u8; 16];
                vst1q_u8(ks.as_mut_ptr(), self.enc1_vec(vld1q_u8(b.as_ptr())));
                for i in 0..rem {
                    *dp.add(i) = *sp.add(i) ^ ks[i];
                }
            }
        }
    }

    /// Fused 8-block pipelined GCTR (32-bit big-endian counter increment in last 4 bytes) in-place or src->dst.
    #[target_feature(enable = "aes")]
    pub(super) unsafe fn gcm_ctr_xor(&self, mut j: [u8; 16], src: &[u8], dst: &mut [u8]) {
        unsafe {
            let rounds = self.rounds;
            let mut n = u32::from_be_bytes(j[12..16].try_into().expect("4 bytes"));
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr();
            let mut rem = src.len();
            while rem >= 128 {
                let mut c = [[0u8; 16]; 8];
                for blk in &mut c {
                    n = n.wrapping_add(1);
                    j[12..16].copy_from_slice(&n.to_be_bytes());
                    *blk = j;
                }
                let mut s0 = vld1q_u8(c[0].as_ptr());
                let mut s1 = vld1q_u8(c[1].as_ptr());
                let mut s2 = vld1q_u8(c[2].as_ptr());
                let mut s3 = vld1q_u8(c[3].as_ptr());
                let mut s4 = vld1q_u8(c[4].as_ptr());
                let mut s5 = vld1q_u8(c[5].as_ptr());
                let mut s6 = vld1q_u8(c[6].as_ptr());
                let mut s7 = vld1q_u8(c[7].as_ptr());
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
                vst1q_u8(dp, veorq_u8(veorq_u8(aese(s0, kl1), kl2), vld1q_u8(sp)));
                vst1q_u8(dp.add(16), veorq_u8(veorq_u8(aese(s1, kl1), kl2), vld1q_u8(sp.add(16))));
                vst1q_u8(dp.add(32), veorq_u8(veorq_u8(aese(s2, kl1), kl2), vld1q_u8(sp.add(32))));
                vst1q_u8(dp.add(48), veorq_u8(veorq_u8(aese(s3, kl1), kl2), vld1q_u8(sp.add(48))));
                vst1q_u8(dp.add(64), veorq_u8(veorq_u8(aese(s4, kl1), kl2), vld1q_u8(sp.add(64))));
                vst1q_u8(dp.add(80), veorq_u8(veorq_u8(aese(s5, kl1), kl2), vld1q_u8(sp.add(80))));
                vst1q_u8(dp.add(96), veorq_u8(veorq_u8(aese(s6, kl1), kl2), vld1q_u8(sp.add(96))));
                vst1q_u8(dp.add(112), veorq_u8(veorq_u8(aese(s7, kl1), kl2), vld1q_u8(sp.add(112))));
                sp = sp.add(128);
                dp = dp.add(128);
                rem -= 128;
            }
            while rem >= 16 {
                n = n.wrapping_add(1);
                j[12..16].copy_from_slice(&n.to_be_bytes());
                let ks = self.enc1_vec(vld1q_u8(j.as_ptr()));
                vst1q_u8(dp, veorq_u8(ks, vld1q_u8(sp)));
                sp = sp.add(16);
                dp = dp.add(16);
                rem -= 16;
            }
            if rem > 0 {
                n = n.wrapping_add(1);
                j[12..16].copy_from_slice(&n.to_be_bytes());
                let mut ks = [0u8; 16];
                vst1q_u8(ks.as_mut_ptr(), self.enc1_vec(vld1q_u8(j.as_ptr())));
                for i in 0..rem {
                    *dp.add(i) = *sp.add(i) ^ ks[i];
                }
            }
        }
    }

    /// Fused 8-block pipelined AES-OCB main body loop over full 16-byte blocks (`src.len() == dst.len()`, multiple of 16).
    /// Returns updated `(offset, checksum)`.
    #[target_feature(enable = "aes")]
    pub(super) unsafe fn ocb_crypt_blocks(
        &self,
        encrypt: bool,
        l_table: &[[u8; 16]],
        offset_in: [u8; 16],
        src: &[u8],
        dst: &mut [u8],
    ) -> ([u8; 16], [u8; 16]) {
        unsafe {
            let rounds = self.rounds;
            let mut offset = vld1q_u8(offset_in.as_ptr());
            let mut checksum = vdupq_n_u8(0);
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr();
            let total_blocks = src.len() / 16;
            let mut idx = 0usize;

            if encrypt {
                let l0 = vld1q_u8(l_table[0].as_ptr());
                let l1 = vld1q_u8(l_table[1].as_ptr());
                let l2 = vld1q_u8(l_table[2].as_ptr());
                while idx + 8 <= total_blocks {
                    // For idx = 8k: trailing_zeros of (idx+1..idx+8) are ALWAYS:
                    // +1: 0, +2: 1, +3: 0, +4: 2, +5: 0, +6: 1, +7: 0, +8: (idx+8).trailing_zeros() >= 3!
                    let o0 = veorq_u8(offset, l0);
                    let o1 = veorq_u8(o0, l1);
                    let o2 = veorq_u8(o1, l0);
                    let o3 = veorq_u8(o2, l2);
                    let o4 = veorq_u8(o3, l0);
                    let o5 = veorq_u8(o4, l1);
                    let o6 = veorq_u8(o5, l0);
                    let ntz8 = (idx + 8).trailing_zeros() as usize;
                    let o7 = veorq_u8(o6, vld1q_u8(l_table.get_unchecked(ntz8).as_ptr()));
                    offset = o7;

                    let p0 = vld1q_u8(sp);
                    let p1 = vld1q_u8(sp.add(16));
                    let p2 = vld1q_u8(sp.add(32));
                    let p3 = vld1q_u8(sp.add(48));
                    let p4 = vld1q_u8(sp.add(64));
                    let p5 = vld1q_u8(sp.add(80));
                    let p6 = vld1q_u8(sp.add(96));
                    let p7 = vld1q_u8(sp.add(112));

                    checksum = veorq_u8(
                        checksum,
                        veorq_u8(
                            veorq_u8(veorq_u8(p0, p1), veorq_u8(p2, p3)),
                            veorq_u8(veorq_u8(p4, p5), veorq_u8(p6, p7)),
                        ),
                    );

                    let mut s0 = veorq_u8(p0, o0);
                    let mut s1 = veorq_u8(p1, o1);
                    let mut s2 = veorq_u8(p2, o2);
                    let mut s3 = veorq_u8(p3, o3);
                    let mut s4 = veorq_u8(p4, o4);
                    let mut s5 = veorq_u8(p5, o5);
                    let mut s6 = veorq_u8(p6, o6);
                    let mut s7 = veorq_u8(p7, o7);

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
                    vst1q_u8(dp, veorq_u8(veorq_u8(aese(s0, kl1), kl2), o0));
                    vst1q_u8(dp.add(16), veorq_u8(veorq_u8(aese(s1, kl1), kl2), o1));
                    vst1q_u8(dp.add(32), veorq_u8(veorq_u8(aese(s2, kl1), kl2), o2));
                    vst1q_u8(dp.add(48), veorq_u8(veorq_u8(aese(s3, kl1), kl2), o3));
                    vst1q_u8(dp.add(64), veorq_u8(veorq_u8(aese(s4, kl1), kl2), o4));
                    vst1q_u8(dp.add(80), veorq_u8(veorq_u8(aese(s5, kl1), kl2), o5));
                    vst1q_u8(dp.add(96), veorq_u8(veorq_u8(aese(s6, kl1), kl2), o6));
                    vst1q_u8(dp.add(112), veorq_u8(veorq_u8(aese(s7, kl1), kl2), o7));

                    sp = sp.add(128);
                    dp = dp.add(128);
                    idx += 8;
                }
                while idx < total_blocks {
                    idx += 1;
                    let ntz = idx.trailing_zeros() as usize;
                    offset = veorq_u8(offset, vld1q_u8(l_table.get_unchecked(ntz).as_ptr()));
                    let p = vld1q_u8(sp);
                    checksum = veorq_u8(checksum, p);
                    let c = veorq_u8(self.enc1_vec(veorq_u8(p, offset)), offset);
                    vst1q_u8(dp, c);
                    sp = sp.add(16);
                    dp = dp.add(16);
                }
            } else {
                let l0 = vld1q_u8(l_table[0].as_ptr());
                let l1 = vld1q_u8(l_table[1].as_ptr());
                let l2 = vld1q_u8(l_table[2].as_ptr());
                while idx + 8 <= total_blocks {
                    let o0 = veorq_u8(offset, l0);
                    let o1 = veorq_u8(o0, l1);
                    let o2 = veorq_u8(o1, l0);
                    let o3 = veorq_u8(o2, l2);
                    let o4 = veorq_u8(o3, l0);
                    let o5 = veorq_u8(o4, l1);
                    let o6 = veorq_u8(o5, l0);
                    let ntz8 = (idx + 8).trailing_zeros() as usize;
                    let o7 = veorq_u8(o6, vld1q_u8(l_table.get_unchecked(ntz8).as_ptr()));
                    offset = o7;

                    let mut s0 = veorq_u8(vld1q_u8(sp), o0);
                    let mut s1 = veorq_u8(vld1q_u8(sp.add(16)), o1);
                    let mut s2 = veorq_u8(vld1q_u8(sp.add(32)), o2);
                    let mut s3 = veorq_u8(vld1q_u8(sp.add(48)), o3);
                    let mut s4 = veorq_u8(vld1q_u8(sp.add(64)), o4);
                    let mut s5 = veorq_u8(vld1q_u8(sp.add(80)), o5);
                    let mut s6 = veorq_u8(vld1q_u8(sp.add(96)), o6);
                    let mut s7 = veorq_u8(vld1q_u8(sp.add(112)), o7);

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
                    let p0 = veorq_u8(veorq_u8(aesd(s0, kl1), kl2), o0);
                    let p1 = veorq_u8(veorq_u8(aesd(s1, kl1), kl2), o1);
                    let p2 = veorq_u8(veorq_u8(aesd(s2, kl1), kl2), o2);
                    let p3 = veorq_u8(veorq_u8(aesd(s3, kl1), kl2), o3);
                    let p4 = veorq_u8(veorq_u8(aesd(s4, kl1), kl2), o4);
                    let p5 = veorq_u8(veorq_u8(aesd(s5, kl1), kl2), o5);
                    let p6 = veorq_u8(veorq_u8(aesd(s6, kl1), kl2), o6);
                    let p7 = veorq_u8(veorq_u8(aesd(s7, kl1), kl2), o7);

                    checksum = veorq_u8(
                        checksum,
                        veorq_u8(
                            veorq_u8(veorq_u8(p0, p1), veorq_u8(p2, p3)),
                            veorq_u8(veorq_u8(p4, p5), veorq_u8(p6, p7)),
                        ),
                    );

                    vst1q_u8(dp, p0);
                    vst1q_u8(dp.add(16), p1);
                    vst1q_u8(dp.add(32), p2);
                    vst1q_u8(dp.add(48), p3);
                    vst1q_u8(dp.add(64), p4);
                    vst1q_u8(dp.add(80), p5);
                    vst1q_u8(dp.add(96), p6);
                    vst1q_u8(dp.add(112), p7);

                    sp = sp.add(128);
                    dp = dp.add(128);
                    idx += 8;
                }
                while idx < total_blocks {
                    idx += 1;
                    let ntz = idx.trailing_zeros() as usize;
                    offset = veorq_u8(offset, vld1q_u8(l_table.get_unchecked(ntz).as_ptr()));
                    let p = veorq_u8(self.dec1_vec(veorq_u8(vld1q_u8(sp), offset)), offset);
                    checksum = veorq_u8(checksum, p);
                    vst1q_u8(dp, p);
                    sp = sp.add(16);
                    dp = dp.add(16);
                }
            }

            let mut out_off = [0u8; 16];
            let mut out_chk = [0u8; 16];
            vst1q_u8(out_off.as_mut_ptr(), offset);
            vst1q_u8(out_chk.as_mut_ptr(), checksum);
            (out_off, out_chk)
        }
    }

    /// Single-pass stitched 8-block AES-CTR + 8-block PMULL GHASH for AES-GCM fallback
    /// (AES-192-GCM, non-96-bit IV, and non-128-bit tags). Eliminates the second pass over `src`/`dst`.
    /// `j0` is the initial counter block; counter starts at `inc32(j0)`. Returns final GHASH tag input.
    #[target_feature(enable = "neon,aes")]
    pub(super) unsafe fn gcm_crypt_and_ghash(
        &self,
        ghash_key: &PmullGhashKey,
        encrypt: bool,
        j0: [u8; 16],
        aad: &[u8],
        src: &[u8],
        dst: &mut [u8],
    ) -> [u8; 16] {
        unsafe {
            let rounds = self.rounds;
            let mut y = ghash_key.update_blocks(vdupq_n_u8(0), aad);
            let mut ctr = u32::from_be_bytes([j0[12], j0[13], j0[14], j0[15]]);
            let mut block_tpl = j0;
            let mut sp = src.as_ptr();
            let mut dp = dst.as_mut_ptr();
            let mut rem = src.len();

            while rem >= 128 {
                let mut mk = || {
                    ctr = ctr.wrapping_add(1);
                    block_tpl[12..16].copy_from_slice(&ctr.to_be_bytes());
                    vld1q_u8(block_tpl.as_ptr())
                };
                let mut s0 = mk();
                let mut s1 = mk();
                let mut s2 = mk();
                let mut s3 = mk();
                let mut s4 = mk();
                let mut s5 = mk();
                let mut s6 = mk();
                let mut s7 = mk();

                let p0 = vld1q_u8(sp);
                let p1 = vld1q_u8(sp.add(16));
                let p2 = vld1q_u8(sp.add(32));
                let p3 = vld1q_u8(sp.add(48));
                let p4 = vld1q_u8(sp.add(64));
                let p5 = vld1q_u8(sp.add(80));
                let p6 = vld1q_u8(sp.add(96));
                let p7 = vld1q_u8(sp.add(112));

                if !encrypt {
                    // Decrypt: GHASH consumes ciphertext `p0..p7` immediately; interleave PMULL with AES rounds!
                    let x0 = veorq_u8(y, bswap128(p0));
                    let x1 = bswap128(p1);
                    let x2 = bswap128(p2);
                    let x3 = bswap128(p3);
                    let x4 = bswap128(p4);
                    let x5 = bswap128(p5);
                    let x6 = bswap128(p6);
                    let x7 = bswap128(p7);

                    let mut gh = pmull_hi(x0, ghash_key.h_pow[7]);
                    let mut gl = pmull_lo(x0, ghash_key.h_pow[7]);
                    let mut gm = pmull_lo(veorq_u8(x0, vextq_u8::<8>(x0, x0)), ghash_key.h_mid[7]);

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
                        match r {
                            0 => {
                                gh = veorq_u8(gh, pmull_hi(x1, ghash_key.h_pow[6]));
                                gl = veorq_u8(gl, pmull_lo(x1, ghash_key.h_pow[6]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x1, vextq_u8::<8>(x1, x1)), ghash_key.h_mid[6]));
                            }
                            1 => {
                                gh = veorq_u8(gh, pmull_hi(x2, ghash_key.h_pow[5]));
                                gl = veorq_u8(gl, pmull_lo(x2, ghash_key.h_pow[5]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x2, vextq_u8::<8>(x2, x2)), ghash_key.h_mid[5]));
                            }
                            2 => {
                                gh = veorq_u8(gh, pmull_hi(x3, ghash_key.h_pow[4]));
                                gl = veorq_u8(gl, pmull_lo(x3, ghash_key.h_pow[4]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x3, vextq_u8::<8>(x3, x3)), ghash_key.h_mid[4]));
                            }
                            3 => {
                                gh = veorq_u8(gh, pmull_hi(x4, ghash_key.h_pow[3]));
                                gl = veorq_u8(gl, pmull_lo(x4, ghash_key.h_pow[3]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x4, vextq_u8::<8>(x4, x4)), ghash_key.h_mid[3]));
                            }
                            4 => {
                                gh = veorq_u8(gh, pmull_hi(x5, ghash_key.h_pow[2]));
                                gl = veorq_u8(gl, pmull_lo(x5, ghash_key.h_pow[2]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x5, vextq_u8::<8>(x5, x5)), ghash_key.h_mid[2]));
                            }
                            5 => {
                                gh = veorq_u8(gh, pmull_hi(x6, ghash_key.h_pow[1]));
                                gl = veorq_u8(gl, pmull_lo(x6, ghash_key.h_pow[1]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x6, vextq_u8::<8>(x6, x6)), ghash_key.h_mid[1]));
                            }
                            6 => {
                                gh = veorq_u8(gh, pmull_hi(x7, ghash_key.h_pow[0]));
                                gl = veorq_u8(gl, pmull_lo(x7, ghash_key.h_pow[0]));
                                gm = veorq_u8(gm, pmull_lo(veorq_u8(x7, vextq_u8::<8>(x7, x7)), ghash_key.h_mid[0]));
                            }
                            7 => {
                                y = karatsuba_finish(gh, gm, gl);
                            }
                            _ => {}
                        }
                    }
                    let kl1 = *self.enc.get_unchecked(rounds - 1);
                    let kl2 = *self.enc.get_unchecked(rounds);
                    vst1q_u8(dp, veorq_u8(veorq_u8(aese(s0, kl1), kl2), p0));
                    vst1q_u8(dp.add(16), veorq_u8(veorq_u8(aese(s1, kl1), kl2), p1));
                    vst1q_u8(dp.add(32), veorq_u8(veorq_u8(aese(s2, kl1), kl2), p2));
                    vst1q_u8(dp.add(48), veorq_u8(veorq_u8(aese(s3, kl1), kl2), p3));
                    vst1q_u8(dp.add(64), veorq_u8(veorq_u8(aese(s4, kl1), kl2), p4));
                    vst1q_u8(dp.add(80), veorq_u8(veorq_u8(aese(s5, kl1), kl2), p5));
                    vst1q_u8(dp.add(96), veorq_u8(veorq_u8(aese(s6, kl1), kl2), p6));
                    vst1q_u8(dp.add(112), veorq_u8(veorq_u8(aese(s7, kl1), kl2), p7));
                } else {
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
                    let c0 = veorq_u8(veorq_u8(aese(s0, kl1), kl2), p0);
                    let c1 = veorq_u8(veorq_u8(aese(s1, kl1), kl2), p1);
                    let c2 = veorq_u8(veorq_u8(aese(s2, kl1), kl2), p2);
                    let c3 = veorq_u8(veorq_u8(aese(s3, kl1), kl2), p3);
                    let c4 = veorq_u8(veorq_u8(aese(s4, kl1), kl2), p4);
                    let c5 = veorq_u8(veorq_u8(aese(s5, kl1), kl2), p5);
                    let c6 = veorq_u8(veorq_u8(aese(s6, kl1), kl2), p6);
                    let c7 = veorq_u8(veorq_u8(aese(s7, kl1), kl2), p7);
                    vst1q_u8(dp, c0);
                    vst1q_u8(dp.add(16), c1);
                    vst1q_u8(dp.add(32), c2);
                    vst1q_u8(dp.add(48), c3);
                    vst1q_u8(dp.add(64), c4);
                    vst1q_u8(dp.add(80), c5);
                    vst1q_u8(dp.add(96), c6);
                    vst1q_u8(dp.add(112), c7);
                    y = ghash_key.update_8_vecs(y, [c0, c1, c2, c3, c4, c5, c6, c7]);
                }

                sp = sp.add(128);
                dp = dp.add(128);
                rem -= 128;
            }

            // Remaining < 128 bytes
            let tail_start = src.len() - rem;
            while rem >= 16 {
                ctr = ctr.wrapping_add(1);
                block_tpl[12..16].copy_from_slice(&ctr.to_be_bytes());
                let ks = self.enc1_vec(vld1q_u8(block_tpl.as_ptr()));
                let pt = vld1q_u8(sp);
                vst1q_u8(dp, veorq_u8(ks, pt));
                sp = sp.add(16);
                dp = dp.add(16);
                rem -= 16;
            }
            if rem > 0 {
                ctr = ctr.wrapping_add(1);
                block_tpl[12..16].copy_from_slice(&ctr.to_be_bytes());
                let ks = self.enc1_vec(vld1q_u8(block_tpl.as_ptr()));
                let mut ks_bytes = [0u8; 16];
                vst1q_u8(ks_bytes.as_mut_ptr(), ks);
                for i in 0..rem {
                    *dp.add(i) = *sp.add(i) ^ ks_bytes[i];
                }
            }
            if tail_start < src.len() {
                let tail = if encrypt { &dst[tail_start..] } else { &src[tail_start..] };
                y = ghash_key.update_blocks(y, tail);
            }

            let mut lengths = [0u8; 16];
            lengths[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
            lengths[8..].copy_from_slice(&((src.len() as u64) * 8).to_be_bytes());
            y = ghash_key.update_blocks(y, &lengths);
            let mut out = [0u8; 16];
            vst1q_u8(out.as_mut_ptr(), bswap128(y));
            out
        }
    }
}

// ----- ARMv8 PMULL GHASH (8-block Karatsuba aggregated over POLYVAL) ---------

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

/// Cached GHASH key powers `H^1 .. H^8` in POLYVAL representation for 8-block aggregated PMULL GHASH.
pub(super) struct PmullGhashKey {
    /// `[H^1, H^2, ..., H^8]` in POLYVAL domain.
    h_pow: [uint8x16_t; 8],
    /// Pre-XORed `(hi ^ lo)` halves for Karatsuba middle product.
    h_mid: [uint8x16_t; 8],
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
            let h5 = polyval_mul(h4, h1);
            let h6 = polyval_mul(h4, h2);
            let h7 = polyval_mul(h4, h3);
            let h8 = polyval_mul(h4, h4);
            let h_pow = [h1, h2, h3, h4, h5, h6, h7, h8];
            let mid = |v| veorq_u8(v, vextq_u8::<8>(v, v));
            let h_mid = [mid(h1), mid(h2), mid(h3), mid(h4), mid(h5), mid(h6), mid(h7), mid(h8)];
            Self { h_pow, h_mid }
        }
    }

    #[inline]
    #[target_feature(enable = "neon,aes")]
    unsafe fn update_8_vecs(&self, y: uint8x16_t, c: [uint8x16_t; 8]) -> uint8x16_t {
        unsafe {
            let x0 = veorq_u8(y, bswap128(c[0]));
            let x1 = bswap128(c[1]);
            let x2 = bswap128(c[2]);
            let x3 = bswap128(c[3]);
            let x4 = bswap128(c[4]);
            let x5 = bswap128(c[5]);
            let x6 = bswap128(c[6]);
            let x7 = bswap128(c[7]);
            let mut h = pmull_hi(x0, self.h_pow[7]);
            let mut l = pmull_lo(x0, self.h_pow[7]);
            let mut m = pmull_lo(veorq_u8(x0, vextq_u8::<8>(x0, x0)), self.h_mid[7]);

            let xs = [x1, x2, x3, x4, x5, x6, x7];
            for (idx, &x) in xs.iter().enumerate() {
                let p = 6 - idx;
                h = veorq_u8(h, pmull_hi(x, self.h_pow[p]));
                l = veorq_u8(l, pmull_lo(x, self.h_pow[p]));
                m = veorq_u8(m, pmull_lo(veorq_u8(x, vextq_u8::<8>(x, x)), self.h_mid[p]));
            }
            karatsuba_finish(h, m, l)
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn update_blocks(&self, mut y: uint8x16_t, data: &[u8]) -> uint8x16_t {
        unsafe {
            let mut ptr = data.as_ptr();
            let mut rem = data.len();
            while rem >= 128 {
                let c = [
                    vld1q_u8(ptr),
                    vld1q_u8(ptr.add(16)),
                    vld1q_u8(ptr.add(32)),
                    vld1q_u8(ptr.add(48)),
                    vld1q_u8(ptr.add(64)),
                    vld1q_u8(ptr.add(80)),
                    vld1q_u8(ptr.add(96)),
                    vld1q_u8(ptr.add(112)),
                ];
                y = self.update_8_vecs(y, c);
                ptr = ptr.add(128);
                rem -= 128;
            }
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

// ----- ARMv8 Hardware SHA-1 (`sha2` feature on aarch64) ----------------------

/// Compute SHA-1 digest using ARMv8 hardware SHA-1 instructions (`SHA1C`/`SHA1P`/`SHA1M`/`SHA1H`/`SHA1SU0`/`SHA1SU1`).
pub(super) fn sha1_digest(data: &[u8]) -> Option<[u8; 20]> {
    if !std::arch::is_aarch64_feature_detected!("sha2") {
        return None;
    }
    // SAFETY: `sha2` target feature on aarch64 covers ARMv8 SHA-1 + SHA-256 instructions.
    Some(unsafe { sha1_digest_hw(data) })
}

#[target_feature(enable = "sha2")]
unsafe fn sha1_compress_block(state: &mut [u32; 5], block: &[u8; 64]) {
    unsafe {
        let mut abcd = vld1q_u32(state.as_ptr());
        let mut e0 = state[4];

        let mut msg0 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr())));
        let mut msg1 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(16))));
        let mut msg2 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(32))));
        let mut msg3 = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(48))));

        let abcd_saved = abcd;
        let e0_saved = e0;

        let k0 = vdupq_n_u32(0x5a827999);
        let k1 = vdupq_n_u32(0x6ed9eba1);
        let k2 = vdupq_n_u32(0x8f1bbcdc);
        let k3 = vdupq_n_u32(0xca62c1d6);

        let mut tmp0 = vaddq_u32(msg0, k0);
        let mut tmp1 = vaddq_u32(msg1, k0);

        // Rounds 0..3
        let mut e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e0, tmp0);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);

        // Rounds 4..7
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k0);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);

        // Rounds 8..11
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k0);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);

        // Rounds 12..15
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k0);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);

        // Rounds 16..19
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k1);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);

        // Rounds 20..23
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k1);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);

        // Rounds 24..27
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k1);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);

        // Rounds 28..31
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k1);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);

        // Rounds 32..35
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k1);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);

        // Rounds 36..39
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k2);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);

        // Rounds 40..43
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k2);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);

        // Rounds 44..47
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k2);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);

        // Rounds 48..51
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k2);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);

        // Rounds 52..55
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k2);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);

        // Rounds 56..59
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k3);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);

        // Rounds 60..63
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k3);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);

        // Rounds 64..67
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k3);

        // Rounds 68..71
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k3);

        // Rounds 72..75
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k3);

        // Rounds 76..79
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);

        abcd = vaddq_u32(abcd, abcd_saved);
        e0 = e0.wrapping_add(e0_saved);
        vst1q_u32(state.as_mut_ptr(), abcd);
        state[4] = e0;
    }
}

#[target_feature(enable = "sha2")]
unsafe fn sha1_digest_hw(data: &[u8]) -> [u8; 20] {
    unsafe {
        let mut state: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
        let mut chunks = data.chunks_exact(64);
        for chunk in chunks.by_ref() {
            let block: &[u8; 64] = chunk.try_into().expect("64 bytes");
            sha1_compress_block(&mut state, block);
        }
        let rem = chunks.remainder();
        let mut pad = [0u8; 64];
        pad[..rem.len()].copy_from_slice(rem);
        pad[rem.len()] = 0x80;
        let bit_len = (data.len() as u64).wrapping_mul(8);
        if rem.len() >= 56 {
            sha1_compress_block(&mut state, &pad);
            pad = [0u8; 64];
        }
        pad[56..64].copy_from_slice(&bit_len.to_be_bytes());
        sha1_compress_block(&mut state, &pad);

        let mut out = [0u8; 20];
        for (i, &w) in state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }
}

/// Compute SHA-1 over multiple slices using ARMv8 hardware SHA-1 instructions.
pub(super) fn sha1_digest_parts(parts: &[&[u8]]) -> Option<[u8; 20]> {
    if !std::arch::is_aarch64_feature_detected!("sha2") {
        return None;
    }
    Some(unsafe { sha1_digest_parts_hw(SHA1_IV, 0, parts) })
}

const SHA1_IV: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];

#[target_feature(enable = "sha2")]
unsafe fn sha1_digest_parts_hw(mut state: [u32; 5], prefix_bytes: u64, parts: &[&[u8]]) -> [u8; 20] {
    unsafe {
        let mut buf = [0u8; 64];
        let mut fill = 0usize;
        let mut total_bytes = prefix_bytes;
        for &part in parts {
            total_bytes = total_bytes.wrapping_add(part.len() as u64);
            let mut slice = part;
            if fill > 0 {
                let take = (64 - fill).min(slice.len());
                buf[fill..fill + take].copy_from_slice(&slice[..take]);
                fill += take;
                slice = &slice[take..];
                if fill == 64 {
                    sha1_compress_block(&mut state, &buf);
                    fill = 0;
                }
            }
            let mut chunks = slice.chunks_exact(64);
            for chunk in chunks.by_ref() {
                let block: &[u8; 64] = chunk.try_into().expect("64 bytes");
                sha1_compress_block(&mut state, block);
            }
            let rem = chunks.remainder();
            if !rem.is_empty() {
                buf[..rem.len()].copy_from_slice(rem);
                fill = rem.len();
            }
        }
        buf[fill] = 0x80;
        buf[fill + 1..].fill(0);
        if fill >= 56 {
            sha1_compress_block(&mut state, &buf);
            buf = [0u8; 64];
        }
        buf[56..64].copy_from_slice(&total_bytes.wrapping_mul(8).to_be_bytes());
        sha1_compress_block(&mut state, &buf);
        let mut out = [0u8; 20];
        for (i, &w) in state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }
}

/// Register-to-register single-block ARMv8 SHA-1 compression for a 20-byte message `(m_abcd, m_e)`
/// padded to total length 84 bytes (672 bits = 64B HMAC ipad/opad + 20B inner/outer digest).
#[inline]
#[target_feature(enable = "sha2")]
unsafe fn sha1_compress_hmac20_regs(
    init_abcd: uint32x4_t,
    init_e: u32,
    m_abcd: uint32x4_t,
    m_e: u32,
    k0: uint32x4_t,
    k1: uint32x4_t,
    k2: uint32x4_t,
    k3: uint32x4_t,
    msg2_init: uint32x4_t,
    msg3_init: uint32x4_t,
) -> (uint32x4_t, u32) {
    let mut abcd = init_abcd;
        let mut e0 = init_e;

        let mut msg0 = m_abcd;
        let mut msg1 = vsetq_lane_u32::<1>(0x8000_0000, vsetq_lane_u32::<0>(m_e, msg2_init));
        let mut msg2 = msg2_init;
        let mut msg3 = msg3_init;

        let mut tmp0 = vaddq_u32(msg0, k0);
        let mut tmp1 = vaddq_u32(msg1, k0);

        // Rounds 0..3
        let mut e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e0, tmp0);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);
        // Rounds 4..7
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k0);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);
        // Rounds 8..11
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k0);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);
        // Rounds 12..15
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k0);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);
        // Rounds 16..19
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1cq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k1);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);
        // Rounds 20..23
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k1);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);
        // Rounds 24..27
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k1);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);
        // Rounds 28..31
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k1);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);
        // Rounds 32..35
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k1);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);
        // Rounds 36..39
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k2);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);
        // Rounds 40..43
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k2);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);
        // Rounds 44..47
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k2);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);
        // Rounds 48..51
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k2);
        msg0 = vsha1su1q_u32(vsha1su0q_u32(msg0, msg1, msg2), msg3);
        // Rounds 52..55
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k2);
        msg1 = vsha1su1q_u32(vsha1su0q_u32(msg1, msg2, msg3), msg0);
        // Rounds 56..59
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1mq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k3);
        msg2 = vsha1su1q_u32(vsha1su0q_u32(msg2, msg3, msg0), msg1);
        // Rounds 60..63
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg0, k3);
        msg3 = vsha1su1q_u32(vsha1su0q_u32(msg3, msg0, msg1), msg2);
        // Rounds 64..67
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg1, k3);
        // Rounds 68..71
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);
        tmp0 = vaddq_u32(msg2, k3);
        // Rounds 72..75
        e1 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e0, tmp0);
        tmp1 = vaddq_u32(msg3, k3);
        // Rounds 76..79
        e0 = vsha1h_u32(vgetq_lane_u32::<0>(abcd));
        abcd = vsha1pq_u32(abcd, e1, tmp1);

        (vaddq_u32(abcd, init_abcd), e0.wrapping_add(init_e))
}

/// Precomputed ARMv8 hardware HMAC-SHA1 key (ipad & opad SHA-1 midstates).
pub(super) struct HmacSha1Key {
    ipad_state: [u32; 5],
    opad_state: [u32; 5],
}

impl HmacSha1Key {
    pub(super) fn new(key: &[u8]) -> Option<Self> {
        if !std::arch::is_aarch64_feature_detected!("sha2") {
            return None;
        }
        Some(unsafe { Self::new_hw(key) })
    }

    #[target_feature(enable = "sha2")]
    unsafe fn new_hw(key: &[u8]) -> Self {
        unsafe {
            let mut key_block = [0u8; 64];
            if key.len() > 64 {
                let h = sha1_digest_hw(key);
                key_block[..20].copy_from_slice(&h);
            } else {
                key_block[..key.len()].copy_from_slice(key);
            }
            let mut ipad = [0u8; 64];
            let mut opad = [0u8; 64];
            for i in 0..64 {
                ipad[i] = key_block[i] ^ 0x36;
                opad[i] = key_block[i] ^ 0x5c;
            }
            let mut ipad_state = SHA1_IV;
            let mut opad_state = SHA1_IV;
            sha1_compress_block(&mut ipad_state, &ipad);
            sha1_compress_block(&mut opad_state, &opad);
            Self { ipad_state, opad_state }
        }
    }

    pub(super) fn sign(&self, data: &[u8]) -> [u8; 20] {
        // SAFETY: `HmacSha1Key` is only constructed when `sha2` feature is detected.
        unsafe { self.sign_parts_hw(&[data]) }
    }

    pub(super) fn verify(&self, data: &[u8], sig: &[u8]) -> bool {
        if sig.len() != 20 {
            return false;
        }
        let expected = self.sign(data);
        let mut diff = 0u8;
        for i in 0..20 {
            diff |= expected[i] ^ sig[i];
        }
        diff == 0
    }

    #[target_feature(enable = "sha2")]
    unsafe fn sign_parts_hw(&self, parts: &[&[u8]]) -> [u8; 20] {
        let inner = unsafe { sha1_digest_parts_hw(self.ipad_state, 64, parts) };
        unsafe { sha1_digest_parts_hw(self.opad_state, 64, &[&inner]) }
    }
}

/// ARMv8 hardware PBKDF2-HMAC-SHA1 keeping the entire inner/outer SHA-1 iteration loop in NEON registers.
/// Returns `true` if hardware SHA-1 ran, `false` if CPU lacks `sha2`.
pub(super) fn pbkdf2_hmac_sha1(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) -> bool {
    let Some(key) = HmacSha1Key::new(password) else {
        return false;
    };
    unsafe { pbkdf2_hmac_sha1_hw(&key, salt, iterations, out) };
    true
}

#[target_feature(enable = "sha2")]
unsafe fn pbkdf2_hmac_sha1_hw(key: &HmacSha1Key, salt: &[u8], iterations: u32, out: &mut [u8]) {
    unsafe {
        let ipad_abcd = vld1q_u32(key.ipad_state.as_ptr());
        let ipad_e = key.ipad_state[4];
        let opad_abcd = vld1q_u32(key.opad_state.as_ptr());
        let opad_e = key.opad_state[4];
        let k0 = vdupq_n_u32(0x5a827999);
        let k1 = vdupq_n_u32(0x6ed9eba1);
        let k2 = vdupq_n_u32(0x8f1bbcdc);
        let k3 = vdupq_n_u32(0xca62c1d6);
        let msg2_init = vdupq_n_u32(0);
        let msg3_init = vsetq_lane_u32::<3>(672, msg2_init);

        for (i, chunk) in out.chunks_mut(20).enumerate() {
            let block_idx = ((i + 1) as u32).to_be_bytes();
            let u1 = key.sign_parts_hw(&[salt, &block_idx]);
            let mut u_abcd = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(u1.as_ptr())));
            let mut u_e = u32::from_be_bytes([u1[16], u1[17], u1[18], u1[19]]);
            let mut acc_abcd = u_abcd;
            let mut acc_e = u_e;

            for _ in 1..iterations {
                let (in_abcd, in_e) = sha1_compress_hmac20_regs(
                    ipad_abcd, ipad_e, u_abcd, u_e, k0, k1, k2, k3, msg2_init, msg3_init,
                );
                let (out_abcd, out_e) = sha1_compress_hmac20_regs(
                    opad_abcd, opad_e, in_abcd, in_e, k0, k1, k2, k3, msg2_init, msg3_init,
                );
                u_abcd = out_abcd;
                u_e = out_e;
                acc_abcd = veorq_u32(acc_abcd, u_abcd);
                acc_e ^= u_e;
            }

            let mut block_out = [0u8; 20];
            vst1q_u8(block_out.as_mut_ptr(), vrev32q_u8(vreinterpretq_u8_u32(acc_abcd)));
            block_out[16..20].copy_from_slice(&acc_e.to_be_bytes());
            chunk.copy_from_slice(&block_out[..chunk.len()]);
        }
    }
}
