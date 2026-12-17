//! ARMv8 Cryptography Extensions backend for AES (128/192/256) and PMULL GHASH.
//!
//! RustCrypto's `aes 0.8` and `polyval 0.6` gate ARMv8 intrinsics behind opt-in `--cfg` flags
//! (`aes_armv8`, `polyval_armv8`). This module provides runtime-detected (`aes` target feature,
//! which includes PMULL on ARMv8) hardware AES with 8-way register-pipelined block processing
//! and 8-way aggregated Karatsuba PMULL GHASH.

#![cfg(target_arch = "aarch64")]

use std::arch::aarch64::*;

pub(crate) fn has_aes() -> bool {
    std::arch::is_aarch64_feature_detected!("aes")
}

/// ARMv8 AES key schedule for AES-128 (10 rounds), AES-192 (12 rounds), or AES-256 (14 rounds).
pub(crate) struct Armv8Aes {
    enc: [[u8; 16]; 15],
    dec: [[u8; 16]; 15],
    rounds: usize,
}

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn sub_word(w: u32) -> u32 {
    let v = vreinterpretq_u8_u32(vdupq_n_u32(w));
    let s = vaeseq_u8(v, vdupq_n_u8(0));
    vgetq_lane_u32::<0>(vreinterpretq_u32_u8(s))
}

#[target_feature(enable = "neon,aes")]
unsafe fn expand_key(key: &[u8]) -> Armv8Aes {
    unsafe {
        let nk = key.len() / 4; // 4, 6, or 8
        let rounds = nk + 6; // 10, 12, or 14
        let total_words = 4 * (rounds + 1);
        let mut w = [0u32; 60];
        for i in 0..nk {
            w[i] = u32::from_ne_bytes(key[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in nk..total_words {
            let mut temp = w[i - 1];
            if i % nk == 0 {
                // RotWord (little-endian bytes [b0,b1,b2,b3] -> [b1,b2,b3,b0] is rotate_right(8))
                temp = sub_word(temp.rotate_right(8)) ^ (RCON[i / nk - 1] as u32);
            } else if nk > 6 && i % nk == 4 {
                temp = sub_word(temp);
            }
            w[i] = w[i - nk] ^ temp;
        }

        let mut enc = [[0u8; 16]; 15];
        for r in 0..=rounds {
            for j in 0..4 {
                enc[r][j * 4..j * 4 + 4].copy_from_slice(&w[r * 4 + j].to_ne_bytes());
            }
        }

        // Equivalent Inverse Cipher schedule for ARMv8 vaesdq + vaesimcq:
        // dec[0] = enc[rounds], dec[rounds] = enc[0], dec[r] = InvMixColumns(enc[rounds - r]).
        let mut dec = [[0u8; 16]; 15];
        dec[0] = enc[rounds];
        dec[rounds] = enc[0];
        for r in 1..rounds {
            let k = vld1q_u8(enc[rounds - r].as_ptr());
            let ik = vaesimcq_u8(k);
            vst1q_u8(dec[r].as_mut_ptr(), ik);
        }

        Armv8Aes { enc, dec, rounds }
    }
}

impl Armv8Aes {
    pub(crate) fn new(key: &[u8]) -> Self {
        debug_assert!(matches!(key.len(), 16 | 24 | 32));
        // SAFETY: caller checked `has_aes()`.
        unsafe { expand_key(key) }
    }

    #[inline]
    #[target_feature(enable = "neon,aes")]
    unsafe fn enc1(&self, mut b: uint8x16_t) -> uint8x16_t {
        unsafe {
            let rk = self.enc.as_ptr();
            let rounds = self.rounds;
            for r in 0..rounds - 1 {
                b = vaesmcq_u8(vaeseq_u8(b, vld1q_u8((*rk.add(r)).as_ptr())));
            }
            b = vaeseq_u8(b, vld1q_u8((*rk.add(rounds - 1)).as_ptr()));
            veorq_u8(b, vld1q_u8((*rk.add(rounds)).as_ptr()))
        }
    }

    #[inline]
    #[target_feature(enable = "neon,aes")]
    unsafe fn dec1(&self, mut b: uint8x16_t) -> uint8x16_t {
        unsafe {
            let rk = self.dec.as_ptr();
            let rounds = self.rounds;
            for r in 0..rounds - 1 {
                b = vaesimcq_u8(vaesdq_u8(b, vld1q_u8((*rk.add(r)).as_ptr())));
            }
            b = vaesdq_u8(b, vld1q_u8((*rk.add(rounds - 1)).as_ptr()));
            veorq_u8(b, vld1q_u8((*rk.add(rounds)).as_ptr()))
        }
    }

    #[inline]
    #[target_feature(enable = "neon,aes")]
    unsafe fn enc8(&self, mut b: [uint8x16_t; 8]) -> [uint8x16_t; 8] {
        unsafe {
            let rk = self.enc.as_ptr();
            let rounds = self.rounds;
            for r in 0..rounds - 1 {
                let k = vld1q_u8((*rk.add(r)).as_ptr());
                b[0] = vaesmcq_u8(vaeseq_u8(b[0], k));
                b[1] = vaesmcq_u8(vaeseq_u8(b[1], k));
                b[2] = vaesmcq_u8(vaeseq_u8(b[2], k));
                b[3] = vaesmcq_u8(vaeseq_u8(b[3], k));
                b[4] = vaesmcq_u8(vaeseq_u8(b[4], k));
                b[5] = vaesmcq_u8(vaeseq_u8(b[5], k));
                b[6] = vaesmcq_u8(vaeseq_u8(b[6], k));
                b[7] = vaesmcq_u8(vaeseq_u8(b[7], k));
            }
            let k_pen = vld1q_u8((*rk.add(rounds - 1)).as_ptr());
            let k_last = vld1q_u8((*rk.add(rounds)).as_ptr());
            for v in &mut b {
                *v = veorq_u8(vaeseq_u8(*v, k_pen), k_last);
            }
            b
        }
    }

    #[inline]
    #[target_feature(enable = "neon,aes")]
    unsafe fn dec8(&self, mut b: [uint8x16_t; 8]) -> [uint8x16_t; 8] {
        unsafe {
            let rk = self.dec.as_ptr();
            let rounds = self.rounds;
            for r in 0..rounds - 1 {
                let k = vld1q_u8((*rk.add(r)).as_ptr());
                b[0] = vaesimcq_u8(vaesdq_u8(b[0], k));
                b[1] = vaesimcq_u8(vaesdq_u8(b[1], k));
                b[2] = vaesimcq_u8(vaesdq_u8(b[2], k));
                b[3] = vaesimcq_u8(vaesdq_u8(b[3], k));
                b[4] = vaesimcq_u8(vaesdq_u8(b[4], k));
                b[5] = vaesimcq_u8(vaesdq_u8(b[5], k));
                b[6] = vaesimcq_u8(vaesdq_u8(b[6], k));
                b[7] = vaesimcq_u8(vaesdq_u8(b[7], k));
            }
            let k_pen = vld1q_u8((*rk.add(rounds - 1)).as_ptr());
            let k_last = vld1q_u8((*rk.add(rounds)).as_ptr());
            for v in &mut b {
                *v = veorq_u8(vaesdq_u8(*v, k_pen), k_last);
            }
            b
        }
    }

    pub(crate) fn encrypt_block(&self, block: &mut [u8; 16]) {
        unsafe {
            self.encrypt_block_inner(block);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn encrypt_block_inner(&self, block: &mut [u8; 16]) {
        unsafe {
            let v = vld1q_u8(block.as_ptr());
            let out = self.enc1(v);
            vst1q_u8(block.as_mut_ptr(), out);
        }
    }

    pub(crate) fn encrypt_blocks(&self, blocks: &mut [aes::Block]) {
        unsafe {
            self.encrypt_blocks_inner(blocks);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn encrypt_blocks_inner(&self, blocks: &mut [aes::Block]) {
        unsafe {
            let mut ptr = blocks.as_mut_ptr() as *mut u8;
            let mut rem = blocks.len();
            while rem >= 8 {
                let b = [
                    vld1q_u8(ptr),
                    vld1q_u8(ptr.add(16)),
                    vld1q_u8(ptr.add(32)),
                    vld1q_u8(ptr.add(48)),
                    vld1q_u8(ptr.add(64)),
                    vld1q_u8(ptr.add(80)),
                    vld1q_u8(ptr.add(96)),
                    vld1q_u8(ptr.add(112)),
                ];
                let out = self.enc8(b);
                for (i, v) in out.into_iter().enumerate() {
                    vst1q_u8(ptr.add(i * 16), v);
                }
                ptr = ptr.add(128);
                rem -= 8;
            }
            while rem > 0 {
                let v = vld1q_u8(ptr);
                vst1q_u8(ptr, self.enc1(v));
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    pub(crate) fn decrypt_blocks(&self, blocks: &mut [aes::Block]) {
        unsafe {
            self.decrypt_blocks_inner(blocks);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn decrypt_blocks_inner(&self, blocks: &mut [aes::Block]) {
        unsafe {
            let mut ptr = blocks.as_mut_ptr() as *mut u8;
            let mut rem = blocks.len();
            while rem >= 8 {
                let b = [
                    vld1q_u8(ptr),
                    vld1q_u8(ptr.add(16)),
                    vld1q_u8(ptr.add(32)),
                    vld1q_u8(ptr.add(48)),
                    vld1q_u8(ptr.add(64)),
                    vld1q_u8(ptr.add(80)),
                    vld1q_u8(ptr.add(96)),
                    vld1q_u8(ptr.add(112)),
                ];
                let out = self.dec8(b);
                for (i, v) in out.into_iter().enumerate() {
                    vst1q_u8(ptr.add(i * 16), v);
                }
                ptr = ptr.add(128);
                rem -= 8;
            }
            while rem > 0 {
                let v = vld1q_u8(ptr);
                vst1q_u8(ptr, self.dec1(v));
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    pub(crate) fn cbc_encrypt_in_place(&self, iv: &[u8; 16], buf: &mut [u8]) {
        unsafe {
            self.cbc_encrypt_inner(iv, buf);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn cbc_encrypt_inner(&self, iv: &[u8; 16], buf: &mut [u8]) {
        unsafe {
            let mut chain = vld1q_u8(iv.as_ptr());
            let mut ptr = buf.as_mut_ptr();
            let mut rem = buf.len() / 16;
            while rem > 0 {
                let blk = veorq_u8(vld1q_u8(ptr), chain);
                chain = self.enc1(blk);
                vst1q_u8(ptr, chain);
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    pub(crate) fn cbc_decrypt_in_place(&self, iv: &[u8; 16], buf: &mut [u8]) {
        unsafe {
            self.cbc_decrypt_inner(iv, buf);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn cbc_decrypt_inner(&self, iv: &[u8; 16], buf: &mut [u8]) {
        unsafe {
            let mut chain = vld1q_u8(iv.as_ptr());
            let mut ptr = buf.as_mut_ptr();
            let mut rem = buf.len() / 16;
            while rem >= 8 {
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
                let d = self.dec8(c);
                vst1q_u8(ptr, veorq_u8(d[0], chain));
                vst1q_u8(ptr.add(16), veorq_u8(d[1], c[0]));
                vst1q_u8(ptr.add(32), veorq_u8(d[2], c[1]));
                vst1q_u8(ptr.add(48), veorq_u8(d[3], c[2]));
                vst1q_u8(ptr.add(64), veorq_u8(d[4], c[3]));
                vst1q_u8(ptr.add(80), veorq_u8(d[5], c[4]));
                vst1q_u8(ptr.add(96), veorq_u8(d[6], c[5]));
                vst1q_u8(ptr.add(112), veorq_u8(d[7], c[6]));
                chain = c[7];
                ptr = ptr.add(128);
                rem -= 8;
            }
            while rem > 0 {
                let c = vld1q_u8(ptr);
                let d = self.dec1(c);
                vst1q_u8(ptr, veorq_u8(d, chain));
                chain = c;
                ptr = ptr.add(16);
                rem -= 1;
            }
        }
    }

    pub(crate) fn ctr_apply_in_place(&self, mut value: u128, mask: u128, buf: &mut [u8]) {
        unsafe {
            self.ctr_apply_inner(&mut value, mask, buf);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn ctr_apply_inner(&self, value: &mut u128, mask: u128, buf: &mut [u8]) {
        unsafe {
            let mut v = *value;
            let mut ptr = buf.as_mut_ptr();
            let mut rem = buf.len();
            while rem >= 128 {
                let mut ctrs = [vdupq_n_u8(0); 8];
                for slot in &mut ctrs {
                    let bytes = v.to_be_bytes();
                    *slot = vld1q_u8(bytes.as_ptr());
                    v = (v & !mask) | (v.wrapping_add(1) & mask);
                }
                let ks = self.enc8(ctrs);
                for (i, k) in ks.into_iter().enumerate() {
                    let p = ptr.add(i * 16);
                    vst1q_u8(p, veorq_u8(vld1q_u8(p), k));
                }
                ptr = ptr.add(128);
                rem -= 128;
            }
            while rem >= 16 {
                let bytes = v.to_be_bytes();
                let ks = self.enc1(vld1q_u8(bytes.as_ptr()));
                vst1q_u8(ptr, veorq_u8(vld1q_u8(ptr), ks));
                v = (v & !mask) | (v.wrapping_add(1) & mask);
                ptr = ptr.add(16);
                rem -= 16;
            }
            if rem > 0 {
                let bytes = v.to_be_bytes();
                let ks = self.enc1(vld1q_u8(bytes.as_ptr()));
                let mut ks_bytes = [0u8; 16];
                vst1q_u8(ks_bytes.as_mut_ptr(), ks);
                for i in 0..rem {
                    *ptr.add(i) ^= ks_bytes[i];
                }
            }
            *value = v;
        }
    }

    pub(crate) fn gcm_ctr_in_place(&self, mut j: [u8; 16], buf: &mut [u8]) {
        unsafe {
            self.gcm_ctr_inner(&mut j, buf);
        }
    }

    #[target_feature(enable = "neon,aes")]
    unsafe fn gcm_ctr_inner(&self, j: &mut [u8; 16], buf: &mut [u8]) {
        unsafe {
            let mut n = u32::from_be_bytes(j[12..].try_into().unwrap());
            let base = vld1q_u8(j.as_ptr());
            let mut ptr = buf.as_mut_ptr();
            let mut rem = buf.len();
            while rem >= 128 {
                let mut ctrs = [base; 8];
                for slot in &mut ctrs {
                    n = n.wrapping_add(1);
                    *slot = vreinterpretq_u8_u32(vsetq_lane_u32::<3>(n.to_be(), vreinterpretq_u32_u8(base)));
                }
                let ks = self.enc8(ctrs);
                for (i, k) in ks.into_iter().enumerate() {
                    let p = ptr.add(i * 16);
                    vst1q_u8(p, veorq_u8(vld1q_u8(p), k));
                }
                ptr = ptr.add(128);
                rem -= 128;
            }
            while rem >= 16 {
                n = n.wrapping_add(1);
                let ctr = vreinterpretq_u8_u32(vsetq_lane_u32::<3>(n.to_be(), vreinterpretq_u32_u8(base)));
                let ks = self.enc1(ctr);
                vst1q_u8(ptr, veorq_u8(vld1q_u8(ptr), ks));
                ptr = ptr.add(16);
                rem -= 16;
            }
            if rem > 0 {
                n = n.wrapping_add(1);
                let ctr = vreinterpretq_u8_u32(vsetq_lane_u32::<3>(n.to_be(), vreinterpretq_u32_u8(base)));
                let ks = self.enc1(ctr);
                let mut ks_bytes = [0u8; 16];
                vst1q_u8(ks_bytes.as_mut_ptr(), ks);
                for i in 0..rem {
                    *ptr.add(i) ^= ks_bytes[i];
                }
            }
        }
    }
}

// ----- ARMv8 PMULL GHASH (bit-reflected GF(2^128) with 8-way Karatsuba aggregation) -----

/// Byte-reverse a 128-bit vector (converts big-endian GHASH bytes to bit-reflected little-endian).
#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn bswap128(v: uint8x16_t) -> uint8x16_t {
    let rev64 = vrev64q_u8(v);
    vextq_u8::<8>(rev64, rev64)
}

/// Shift a 128-bit polynomial left by 1 bit modulo x^128 + x^127 + x^126 + x^121 + 1
/// (reflected GHASH polynomial) so that `pmull(A, H')` produces the exact reflected product.
#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn ghash_precompute_h(h_be: &[u8; 16]) -> uint8x16_t {
    unsafe {
        let h = vreinterpretq_u64_u8(bswap128(vld1q_u8(h_be.as_ptr())));
        // Multiply by x mod (x^128 + x^127 + x^126 + x^121 + 1) in reflected domain:
        // carry = bit 63 of high lane -> mask 0xc200000000000000 in high, 1 in low.
        let lo = vgetq_lane_u64::<0>(h);
        let hi = vgetq_lane_u64::<1>(h);
        let carry = (hi >> 63) as i64;
        let mask = (-carry) as u64;
        let new_hi = (hi << 1) | (lo >> 63);
        let new_lo = lo << 1;
        let red_hi = new_hi ^ (mask & 0xc200_0000_0000_0000);
        let red_lo = new_lo ^ (mask & 1);
        vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(red_lo), vcreate_u64(red_hi)))
    }
}

/// Reduce a 256-bit polynomial `(lo, mid, hi)` modulo the reflected GHASH polynomial
/// `x^128 + x^127 + x^126 + x^121 + 1` (Montgomery-style two-step PMULL reduction).
#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn ghash_reduce(lo: uint8x16_t, mid: uint8x16_t, hi: uint8x16_t) -> uint8x16_t {
    // Combine Karatsuba middle term: t_lo = lo ^ (mid << 64), t_hi = hi ^ (mid >> 64)
    let zero = vdupq_n_u8(0);
    let t_lo = veorq_u8(lo, vextq_u8::<8>(zero, mid));
    let t_hi = veorq_u8(hi, vextq_u8::<8>(mid, zero));

    // Reflected polynomial constant: 0xc200_0000_0000_0000
    let poly = 0xc200_0000_0000_0000u64;
    let t_lo_64 = vreinterpretq_u64_u8(t_lo);

    // First reduction step on low 64 bits of t_lo
    let r0 = vreinterpretq_u8_p128(vmull_p64(vgetq_lane_u64::<0>(t_lo_64), poly));
    let t_lo_swapped = vextq_u8::<8>(t_lo, t_lo);
    let t1 = veorq_u8(t_lo_swapped, r0);

    // Second reduction step on low 64 bits of t1
    let r1 = vreinterpretq_u8_p128(vmull_p64(vgetq_lane_u64::<0>(vreinterpretq_u64_u8(t1)), poly));
    let t1_swapped = vextq_u8::<8>(t1, t1);
    veorq_u8(veorq_u8(t_hi, t1_swapped), r1)
}

/// Single GHASH multiply: `a * h_prime` in GF(2^128).
#[inline]
#[target_feature(enable = "neon,aes")]
unsafe fn ghash_mul(a: uint8x16_t, h: uint8x16_t) -> uint8x16_t {
    unsafe {
        let a64 = vreinterpretq_u64_u8(a);
        let h64 = vreinterpretq_u64_u8(h);
        let a0 = vgetq_lane_u64::<0>(a64);
        let a1 = vgetq_lane_u64::<1>(a64);
        let h0 = vgetq_lane_u64::<0>(h64);
        let h1 = vgetq_lane_u64::<1>(h64);

        let lo = vreinterpretq_u8_p128(vmull_p64(a0, h0));
        let hi = vreinterpretq_u8_p128(vmull_p64(a1, h1));
        let mid = vreinterpretq_u8_p128(vmull_p64(a0 ^ a1, h0 ^ h1));
        let mid = veorq_u8(mid, veorq_u8(lo, hi));
        ghash_reduce(lo, mid, hi)
    }
}

pub(crate) fn gcm_ghash_pmull(h_be: &[u8; 16], aad: &[u8], data: &[u8]) -> [u8; 16] {
    // SAFETY: caller checked `has_aes()`.
    unsafe { gcm_ghash_pmull_inner(h_be, aad, data) }
}

#[target_feature(enable = "neon,aes")]
unsafe fn gcm_ghash_pmull_inner(h_be: &[u8; 16], aad: &[u8], data: &[u8]) -> [u8; 16] {
    unsafe {
        let h1 = ghash_precompute_h(h_be);
        let mut state = vdupq_n_u8(0);

        // Precompute H^2..H^8 only if there are at least 8 blocks of input.
        let total_blocks = aad.len() / 16 + data.len() / 16;
        let powers: Option<([uint8x16_t; 8], [u64; 8], [u64; 8], [u64; 8])> = if total_blocks >= 8 {
            let mut p = [h1; 8];
            for i in 1..8 {
                p[i] = ghash_mul(p[i - 1], h1);
            }
            let mut p0 = [0u64; 8];
            let mut p1 = [0u64; 8];
            let mut px = [0u64; 8];
            for i in 0..8 {
                let q = vreinterpretq_u64_u8(p[i]);
                p0[i] = vgetq_lane_u64::<0>(q);
                p1[i] = vgetq_lane_u64::<1>(q);
                px[i] = p0[i] ^ p1[i];
            }
            Some((p, p0, p1, px))
        } else {
            None
        };

        let mut update_slice = |mut slice: &[u8]| {
            if let Some((_, ref p0, ref p1, ref px)) = powers {
                while slice.len() >= 128 {
                    let ptr = slice.as_ptr();
                    // Block 0 is XORed with current state, multiplied by H^8 (index 7).
                    let b0 = veorq_u8(bswap128(vld1q_u8(ptr)), state);
                    let b0_64 = vreinterpretq_u64_u8(b0);
                    let d0 = vgetq_lane_u64::<0>(b0_64);
                    let d1 = vgetq_lane_u64::<1>(b0_64);

                    let mut lo = vreinterpretq_u8_p128(vmull_p64(d0, p0[7]));
                    let mut hi = vreinterpretq_u8_p128(vmull_p64(d1, p1[7]));
                    let mut mid = vreinterpretq_u8_p128(vmull_p64(d0 ^ d1, px[7]));

                    for i in 1..8 {
                        let bi = bswap128(vld1q_u8(ptr.add(i * 16)));
                        let bi_64 = vreinterpretq_u64_u8(bi);
                        let x0 = vgetq_lane_u64::<0>(bi_64);
                        let x1 = vgetq_lane_u64::<1>(bi_64);
                        let idx = 7 - i;
                        lo = veorq_u8(lo, vreinterpretq_u8_p128(vmull_p64(x0, p0[idx])));
                        hi = veorq_u8(hi, vreinterpretq_u8_p128(vmull_p64(x1, p1[idx])));
                        mid = veorq_u8(mid, vreinterpretq_u8_p128(vmull_p64(x0 ^ x1, px[idx])));
                    }
                    mid = veorq_u8(mid, veorq_u8(lo, hi));
                    state = ghash_reduce(lo, mid, hi);
                    slice = &slice[128..];
                }
            }
            while slice.len() >= 16 {
                let blk = bswap128(vld1q_u8(slice.as_ptr()));
                state = ghash_mul(veorq_u8(state, blk), h1);
                slice = &slice[16..];
            }
            if !slice.is_empty() {
                let mut padded = [0u8; 16];
                padded[..slice.len()].copy_from_slice(slice);
                let blk = bswap128(vld1q_u8(padded.as_ptr()));
                state = ghash_mul(veorq_u8(state, blk), h1);
            }
        };

        update_slice(aad);
        update_slice(data);

        let mut lengths = [0u8; 16];
        lengths[..8].copy_from_slice(&((aad.len() as u64) * 8).to_be_bytes());
        lengths[8..].copy_from_slice(&((data.len() as u64) * 8).to_be_bytes());
        let len_blk = bswap128(vld1q_u8(lengths.as_ptr()));
        state = ghash_mul(veorq_u8(state, len_blk), h1);

        let mut out = [0u8; 16];
        vst1q_u8(out.as_mut_ptr(), bswap128(state));
        out
    }
}
