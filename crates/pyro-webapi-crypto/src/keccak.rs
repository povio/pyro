//! The Keccak family behind the Web Crypto modern algorithms: SHA-3 (FIPS 202), cSHAKE and KMAC
//! (NIST SP 800-185), TurboSHAKE and KangarooTwelve (RFC 9861). One sponge over Keccak-p[1600, n]:
//! 24 rounds for SHA-3, cSHAKE and KMAC, 12 for TurboSHAKE and KangarooTwelve.

const RC: [u64; 24] = [
    0x0000000000000001, 0x0000000000008082, 0x800000000000808a, 0x8000000080008000, 0x000000000000808b,
    0x0000000080000001, 0x8000000080008081, 0x8000000000008009, 0x000000000000008a, 0x0000000000000088,
    0x0000000080008009, 0x000000008000000a, 0x000000008000808b, 0x800000000000008b, 0x8000000000008089,
    0x8000000000008003, 0x8000000000008002, 0x8000000000000080, 0x000000000000800a, 0x800000008000000a,
    0x8000000080008081, 0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
];

#[cfg(target_arch = "aarch64")]
#[inline]
fn has_sha3() -> bool {
    std::arch::is_aarch64_feature_detected!("sha3")
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon,sha3")]
unsafe fn keccak_p_sha3_x2(a: &mut [u64; 25], b: &mut [u64; 25], rounds: usize) {
    use std::arch::aarch64::*;
    let mut s = [vdupq_n_u64(0); 25];
    for i in 0..25 {
        s[i] = vcombine_u64(vcreate_u64(a[i]), vcreate_u64(b[i]));
    }

    for &rc in &RC[24 - rounds..] {
        // Theta
        let c0 = veor3q_u64(veor3q_u64(s[0], s[5], s[10]), s[15], s[20]);
        let c1 = veor3q_u64(veor3q_u64(s[1], s[6], s[11]), s[16], s[21]);
        let c2 = veor3q_u64(veor3q_u64(s[2], s[7], s[12]), s[17], s[22]);
        let c3 = veor3q_u64(veor3q_u64(s[3], s[8], s[13]), s[18], s[23]);
        let c4 = veor3q_u64(veor3q_u64(s[4], s[9], s[14]), s[19], s[24]);

        let d0 = vrax1q_u64(c4, c1);
        let d1 = vrax1q_u64(c0, c2);
        let d2 = vrax1q_u64(c1, c3);
        let d3 = vrax1q_u64(c2, c4);
        let d4 = vrax1q_u64(c3, c0);

        // Fused Theta-XOR + Rho + Pi via XAR (rotr(x ^ y, 64 - rotl))
        let b00 = veorq_u64(s[0], d0);
        let b10 = vxarq_u64::<63>(s[1], d1);
        let b20 = vxarq_u64::<2>(s[2], d2);
        let b05 = vxarq_u64::<36>(s[3], d3);
        let b15 = vxarq_u64::<37>(s[4], d4);

        let b16 = vxarq_u64::<28>(s[5], d0);
        let b01 = vxarq_u64::<20>(s[6], d1);
        let b11 = vxarq_u64::<58>(s[7], d2);
        let b21 = vxarq_u64::<9>(s[8], d3);
        let b06 = vxarq_u64::<44>(s[9], d4);

        let b07 = vxarq_u64::<61>(s[10], d0);
        let b17 = vxarq_u64::<54>(s[11], d1);
        let b02 = vxarq_u64::<21>(s[12], d2);
        let b12 = vxarq_u64::<39>(s[13], d3);
        let b22 = vxarq_u64::<25>(s[14], d4);

        let b23 = vxarq_u64::<23>(s[15], d0);
        let b08 = vxarq_u64::<19>(s[16], d1);
        let b18 = vxarq_u64::<49>(s[17], d2);
        let b03 = vxarq_u64::<43>(s[18], d3);
        let b13 = vxarq_u64::<56>(s[19], d4);

        let b14 = vxarq_u64::<46>(s[20], d0);
        let b24 = vxarq_u64::<62>(s[21], d1);
        let b09 = vxarq_u64::<3>(s[22], d2);
        let b19 = vxarq_u64::<8>(s[23], d3);
        let b04 = vxarq_u64::<50>(s[24], d4);

        // Chi + Iota via BCAX (a ^ (b & !c))
        s[0] = veorq_u64(vbcaxq_u64(b00, b02, b01), vdupq_n_u64(rc));
        s[1] = vbcaxq_u64(b01, b03, b02);
        s[2] = vbcaxq_u64(b02, b04, b03);
        s[3] = vbcaxq_u64(b03, b00, b04);
        s[4] = vbcaxq_u64(b04, b01, b00);

        s[5] = vbcaxq_u64(b05, b07, b06);
        s[6] = vbcaxq_u64(b06, b08, b07);
        s[7] = vbcaxq_u64(b07, b09, b08);
        s[8] = vbcaxq_u64(b08, b05, b09);
        s[9] = vbcaxq_u64(b09, b06, b05);

        s[10] = vbcaxq_u64(b10, b12, b11);
        s[11] = vbcaxq_u64(b11, b13, b12);
        s[12] = vbcaxq_u64(b12, b14, b13);
        s[13] = vbcaxq_u64(b13, b10, b14);
        s[14] = vbcaxq_u64(b14, b11, b10);

        s[15] = vbcaxq_u64(b15, b17, b16);
        s[16] = vbcaxq_u64(b16, b18, b17);
        s[17] = vbcaxq_u64(b17, b19, b18);
        s[18] = vbcaxq_u64(b18, b15, b19);
        s[19] = vbcaxq_u64(b19, b16, b15);

        s[20] = vbcaxq_u64(b20, b22, b21);
        s[21] = vbcaxq_u64(b21, b23, b22);
        s[22] = vbcaxq_u64(b22, b24, b23);
        s[23] = vbcaxq_u64(b23, b20, b24);
        s[24] = vbcaxq_u64(b24, b21, b20);
    }

    for i in 0..25 {
        a[i] = vgetq_lane_u64::<0>(s[i]);
        b[i] = vgetq_lane_u64::<1>(s[i]);
    }
}

/// Keccak-p[1600, rounds]: the last `rounds` of Keccak-f's 24 rounds.
#[inline]
fn keccak_p(a: &mut [u64; 25], rounds: usize) {
    keccak_p_scalar(a, rounds);
}

#[inline]
fn keccak_p_x2(a: &mut [u64; 25], b: &mut [u64; 25], rounds: usize) {
    #[cfg(target_arch = "aarch64")]
    if has_sha3() {
        // SAFETY: `has_sha3()` verified ARMv8.2-SHA3 support.
        unsafe { keccak_p_sha3_x2(a, b, rounds) };
        return;
    }
    keccak_p_scalar(a, rounds);
    keccak_p_scalar(b, rounds);
}

#[inline]
fn keccak_p_scalar(a: &mut [u64; 25], rounds: usize) {
    let [
        mut a00, mut a01, mut a02, mut a03, mut a04,
        mut a05, mut a06, mut a07, mut a08, mut a09,
        mut a10, mut a11, mut a12, mut a13, mut a14,
        mut a15, mut a16, mut a17, mut a18, mut a19,
        mut a20, mut a21, mut a22, mut a23, mut a24,
    ] = *a;

    for &rc in &RC[24 - rounds..] {
        // Theta
        let c0 = a00 ^ a05 ^ a10 ^ a15 ^ a20;
        let c1 = a01 ^ a06 ^ a11 ^ a16 ^ a21;
        let c2 = a02 ^ a07 ^ a12 ^ a17 ^ a22;
        let c3 = a03 ^ a08 ^ a13 ^ a18 ^ a23;
        let c4 = a04 ^ a09 ^ a14 ^ a19 ^ a24;

        let d0 = c4 ^ c1.rotate_left(1);
        let d1 = c0 ^ c2.rotate_left(1);
        let d2 = c1 ^ c3.rotate_left(1);
        let d3 = c2 ^ c4.rotate_left(1);
        let d4 = c3 ^ c0.rotate_left(1);

        a00 ^= d0; a05 ^= d0; a10 ^= d0; a15 ^= d0; a20 ^= d0;
        a01 ^= d1; a06 ^= d1; a11 ^= d1; a16 ^= d1; a21 ^= d1;
        a02 ^= d2; a07 ^= d2; a12 ^= d2; a17 ^= d2; a22 ^= d2;
        a03 ^= d3; a08 ^= d3; a13 ^= d3; a18 ^= d3; a23 ^= d3;
        a04 ^= d4; a09 ^= d4; a14 ^= d4; a19 ^= d4; a24 ^= d4;

        // Rho and Pi
        let t = a01.rotate_left(1);
        a01 = a06.rotate_left(44);
        a06 = a09.rotate_left(20);
        a09 = a22.rotate_left(61);
        a22 = a14.rotate_left(39);
        a14 = a20.rotate_left(18);
        a20 = a02.rotate_left(62);
        a02 = a12.rotate_left(43);
        a12 = a13.rotate_left(25);
        a13 = a19.rotate_left(8);
        a19 = a23.rotate_left(56);
        a23 = a15.rotate_left(41);
        a15 = a04.rotate_left(27);
        a04 = a24.rotate_left(14);
        a24 = a21.rotate_left(2);
        a21 = a08.rotate_left(55);
        a08 = a16.rotate_left(45);
        a16 = a05.rotate_left(36);
        a05 = a03.rotate_left(28);
        a03 = a18.rotate_left(21);
        a18 = a17.rotate_left(15);
        a17 = a11.rotate_left(10);
        a11 = a07.rotate_left(6);
        a07 = a10.rotate_left(3);
        a10 = t;

        // Chi + Iota
        macro_rules! chi_row {
            ($r0:expr, $r1:expr, $r2:expr, $r3:expr, $r4:expr) => {{
                let (t0, t1, t2, t3, t4) = ($r0, $r1, $r2, $r3, $r4);
                $r0 = t0 ^ (!t1 & t2);
                $r1 = t1 ^ (!t2 & t3);
                $r2 = t2 ^ (!t3 & t4);
                $r3 = t3 ^ (!t4 & t0);
                $r4 = t4 ^ (!t0 & t1);
            }};
        }
        chi_row!(a00, a01, a02, a03, a04);
        chi_row!(a05, a06, a07, a08, a09);
        chi_row!(a10, a11, a12, a13, a14);
        chi_row!(a15, a16, a17, a18, a19);
        chi_row!(a20, a21, a22, a23, a24);
        a00 ^= rc;
    }

    *a = [
        a00, a01, a02, a03, a04,
        a05, a06, a07, a08, a09,
        a10, a11, a12, a13, a14,
        a15, a16, a17, a18, a19,
        a20, a21, a22, a23, a24,
    ];
}

pub(super) struct Sponge {
    a: [u64; 25],
    rate: usize,
    rounds: usize,
    /// Bytes of the current block absorbed or squeezed so far.
    pos: usize,
}

impl Sponge {
    /// Every rate used here is a multiple of 8, so a lane never straddles two blocks.
    fn new(rate: usize, rounds: usize) -> Sponge {
        Sponge { a: [0; 25], rate, rounds, pos: 0 }
    }

    pub(super) fn shake128() -> Sponge {
        Sponge::new(168, 24)
    }

    pub(super) fn shake256() -> Sponge {
        Sponge::new(136, 24)
    }

    pub(super) fn absorb(&mut self, mut data: &[u8]) {
        if self.pos == 0 {
            let rate = self.rate;
            while data.len() >= rate {
                let (block, rest) = data.split_at(rate);
                for (lane, chunk) in self.a[..rate / 8].iter_mut().zip(block.chunks_exact(8)) {
                    *lane ^= u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
                }
                keccak_p(&mut self.a, self.rounds);
                data = rest;
            }
        }
        while !data.is_empty() {
            if self.pos.is_multiple_of(8) && data.len() >= 8 {
                self.a[self.pos / 8] ^= u64::from_le_bytes(data[..8].try_into().expect("8 bytes"));
                data = &data[8..];
                self.pos += 8;
            } else {
                self.a[self.pos / 8] ^= (data[0] as u64) << (8 * (self.pos % 8));
                data = &data[1..];
                self.pos += 1;
            }
            if self.pos == self.rate {
                keccak_p(&mut self.a, self.rounds);
                self.pos = 0;
            }
        }
    }

    /// Appends the domain separation byte, pads with 10*1 and switches to squeezing.
    fn finish(&mut self, domain: u8) {
        self.a[self.pos / 8] ^= (domain as u64) << (8 * (self.pos % 8));
        self.a[(self.rate - 1) / 8] ^= 0x80u64 << (8 * ((self.rate - 1) % 8));
        keccak_p(&mut self.a, self.rounds);
        self.pos = 0;
    }

    pub(super) fn finish_shake(&mut self) {
        self.finish(0x1f);
    }

    pub(super) fn squeeze(&mut self, mut out: &mut [u8]) {
        while !out.is_empty() {
            if self.pos == self.rate {
                keccak_p(&mut self.a, self.rounds);
                self.pos = 0;
            }
            if self.pos.is_multiple_of(8) && out.len() >= 8 {
                let take = (self.rate - self.pos).min(out.len()) & !7;
                let (dst, rest) = out.split_at_mut(take);
                for (chunk, &lane) in dst.chunks_exact_mut(8).zip(&self.a[self.pos / 8..]) {
                    chunk.copy_from_slice(&lane.to_le_bytes());
                }
                self.pos += take;
                out = rest;
            } else {
                let take = (self.rate - self.pos).min(out.len()).min(8 - (self.pos % 8));
                let lane = self.a[self.pos / 8].to_le_bytes();
                let off = self.pos % 8;
                out[..take].copy_from_slice(&lane[off..off + take]);
                self.pos += take;
                out = &mut out[take..];
            }
        }
    }

    fn output(mut self, domain: u8, length: usize) -> Vec<u8> {
        self.finish(domain);
        let mut out = vec![0; length];
        self.squeeze(&mut out);
        out
    }
}

/// Two synchronized Keccak sponges running in lockstep using 2-way ARMv8.2-SHA3 when available.
pub(super) struct SpongeX2 {
    a: [u64; 25],
    b: [u64; 25],
    rate: usize,
    rounds: usize,
    pos: usize,
}

impl SpongeX2 {
    fn new(rate: usize, rounds: usize) -> Self {
        Self { a: [0; 25], b: [0; 25], rate, rounds, pos: 0 }
    }

    pub(super) fn shake128() -> Self {
        Self::new(168, 24)
    }

    pub(super) fn shake256() -> Self {
        Self::new(136, 24)
    }

    /// Absorb equal-length slices into both sponges in lockstep.
    pub(super) fn absorb_both(&mut self, mut d0: &[u8], mut d1: &[u8]) {
        debug_assert_eq!(d0.len(), d1.len());
        if self.pos == 0 {
            let rate = self.rate;
            while d0.len() >= rate {
                let (b0, r0) = d0.split_at(rate);
                let (b1, r1) = d1.split_at(rate);
                for (lane, chunk) in self.a[..rate / 8].iter_mut().zip(b0.chunks_exact(8)) {
                    *lane ^= u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
                }
                for (lane, chunk) in self.b[..rate / 8].iter_mut().zip(b1.chunks_exact(8)) {
                    *lane ^= u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
                }
                keccak_p_x2(&mut self.a, &mut self.b, self.rounds);
                d0 = r0;
                d1 = r1;
            }
        }
        while !d0.is_empty() {
            if self.pos.is_multiple_of(8) && d0.len() >= 8 {
                self.a[self.pos / 8] ^= u64::from_le_bytes(d0[..8].try_into().expect("8 bytes"));
                self.b[self.pos / 8] ^= u64::from_le_bytes(d1[..8].try_into().expect("8 bytes"));
                d0 = &d0[8..];
                d1 = &d1[8..];
                self.pos += 8;
            } else {
                let shift = 8 * (self.pos % 8);
                self.a[self.pos / 8] ^= (d0[0] as u64) << shift;
                self.b[self.pos / 8] ^= (d1[0] as u64) << shift;
                d0 = &d0[1..];
                d1 = &d1[1..];
                self.pos += 1;
            }
            if self.pos == self.rate {
                keccak_p_x2(&mut self.a, &mut self.b, self.rounds);
                self.pos = 0;
            }
        }
    }

    pub(super) fn finish(&mut self, domain: u8) {
        let shift = 8 * (self.pos % 8);
        self.a[self.pos / 8] ^= (domain as u64) << shift;
        self.b[self.pos / 8] ^= (domain as u64) << shift;
        let last_idx = (self.rate - 1) / 8;
        let last_shift = 8 * ((self.rate - 1) % 8);
        self.a[last_idx] ^= 0x80u64 << last_shift;
        self.b[last_idx] ^= 0x80u64 << last_shift;
        keccak_p_x2(&mut self.a, &mut self.b, self.rounds);
        self.pos = 0;
    }

    pub(super) fn finish_shake(&mut self) {
        self.finish(0x1f);
    }

    pub(super) fn squeeze_both(&mut self, mut o0: &mut [u8], mut o1: &mut [u8]) {
        debug_assert_eq!(o0.len(), o1.len());
        while !o0.is_empty() {
            if self.pos == self.rate {
                keccak_p_x2(&mut self.a, &mut self.b, self.rounds);
                self.pos = 0;
            }
            if self.pos.is_multiple_of(8) && o0.len() >= 8 {
                let take = (self.rate - self.pos).min(o0.len()) & !7;
                let (dst0, r0) = o0.split_at_mut(take);
                let (dst1, r1) = o1.split_at_mut(take);
                for (chunk, &lane) in dst0.chunks_exact_mut(8).zip(&self.a[self.pos / 8..]) {
                    chunk.copy_from_slice(&lane.to_le_bytes());
                }
                for (chunk, &lane) in dst1.chunks_exact_mut(8).zip(&self.b[self.pos / 8..]) {
                    chunk.copy_from_slice(&lane.to_le_bytes());
                }
                self.pos += take;
                o0 = r0;
                o1 = r1;
            } else {
                let take = (self.rate - self.pos).min(o0.len()).min(8 - (self.pos % 8));
                let l0 = self.a[self.pos / 8].to_le_bytes();
                let l1 = self.b[self.pos / 8].to_le_bytes();
                let off = self.pos % 8;
                o0[..take].copy_from_slice(&l0[off..off + take]);
                o1[..take].copy_from_slice(&l1[off..off + take]);
                self.pos += take;
                o0 = &mut o0[take..];
                o1 = &mut o1[take..];
            }
        }
    }
}

/// left_encode(x) of SP 800-185: the byte count, then x big-endian.
fn left_encode(x: usize, buf: &mut [u8; 9]) -> &[u8] {
    let b = x.to_be_bytes();
    let skip = b.iter().position(|&v| v != 0).unwrap_or(7);
    let count = 8 - skip;
    buf[0] = count as u8;
    buf[1..1 + count].copy_from_slice(&b[skip..]);
    &buf[..1 + count]
}

/// right_encode(x): x big-endian, then the byte count.
fn right_encode(x: usize, buf: &mut [u8; 9]) -> &[u8] {
    let b = x.to_be_bytes();
    let skip = b.iter().position(|&v| v != 0).unwrap_or(7);
    let count = 8 - skip;
    buf[..count].copy_from_slice(&b[skip..]);
    buf[count] = count as u8;
    &buf[..1 + count]
}

/// Absorb bytepad(encode_string(p0) || encode_string(p1)..., rate) without heap allocation.
fn absorb_bytepad_strings(sponge: &mut Sponge, parts: &[&[u8]]) {
    let mut enc = [0u8; 9];
    let rate = sponge.rate;
    let rate_enc = left_encode(rate, &mut enc);
    sponge.absorb(rate_enc);
    for &part in parts {
        let len_enc = left_encode(part.len() * 8, &mut enc);
        sponge.absorb(len_enc);
        sponge.absorb(part);
    }
    if sponge.pos != 0 {
        // Zero-pad remainder of the block: XORing 0s leaves state unchanged, just advance to permutation.
        keccak_p(&mut sponge.a, sponge.rounds);
        sponge.pos = 0;
    }
}

/// cSHAKE with `bits` (128 or 256) of security; with no function name and no customization it is
/// SHAKE (domain 0x1F), otherwise the name and customization are absorbed first (domain 0x04).
fn cshake(bits: usize, function_name: &[u8], customization: &[u8]) -> (Sponge, u8) {
    let mut sponge = Sponge::new(200 - bits / 4, 24);
    if function_name.is_empty() && customization.is_empty() {
        return (sponge, 0x1f);
    }
    absorb_bytepad_strings(&mut sponge, &[function_name, customization]);
    (sponge, 0x04)
}

fn turboshake(bits: usize, data: &[u8], domain: u8, length: usize) -> Vec<u8> {
    let mut sponge = Sponge::new(200 - bits / 4, 12);
    sponge.absorb(data);
    sponge.output(domain, length)
}

/// RFC 9861 length_encode(x): x big-endian without leading zeros, then the byte count (0 for 0).
fn length_encode(x: usize, buf: &mut [u8; 9]) -> &[u8] {
    let b = x.to_be_bytes();
    let skip = b.iter().position(|&v| v != 0).unwrap_or(8);
    let count = 8 - skip;
    buf[..count].copy_from_slice(&b[skip..]);
    buf[count] = count as u8;
    &buf[..1 + count]
}

/// KT128 / KT256 (`bits` 128 or 256): TurboSHAKE over M || C || length_encode(|C|), in one node up
/// to 8192 bytes, else a final node over the first chunk and the chaining values of the others.
fn kangaroo_twelve(bits: usize, message: &[u8], customization: &[u8], length: usize) -> Vec<u8> {
    const CHUNK: usize = 8192;
    let mut len_buf = [0u8; 9];
    let len_enc = length_encode(customization.len(), &mut len_buf);
    let total = message.len() + customization.len() + len_enc.len();
    let rate = 200 - bits / 4;
    if total <= CHUNK {
        let mut sponge = Sponge::new(rate, 12);
        sponge.absorb(message);
        sponge.absorb(customization);
        sponge.absorb(len_enc);
        return sponge.output(0x07, length);
    }

    let mut node = Sponge::new(rate, 12);
    let rem_parts = [message, customization, len_enc];
    let cv_len = bits / 4;
    let num_leaves = (total - CHUNK).div_ceil(CHUNK);

    // Helper: read leaf `leaf_idx` (0-based after the first CHUNK) into a single sponge or slice.
    // Fast path when the leaf lies wholly inside `message` (true for all full leaves except the last).
    let leaf_range = |leaf_idx: usize| -> (usize, usize) {
        let start = CHUNK + leaf_idx * CHUNK;
        let end = (start + CHUNK).min(total);
        (start, end)
    };

    let absorb_range_one = |sponge: &mut Sponge, mut start: usize, end: usize| {
        let mut offset = 0usize;
        for &part in &rem_parts {
            let p_end = offset + part.len();
            if start < p_end && end > offset {
                let s = start - offset;
                let e = (end - offset).min(part.len());
                sponge.absorb(&part[s..e]);
                start = offset + e;
                if start == end {
                    break;
                }
            }
            offset = p_end;
        }
    };

    // Absorb the first 8192 bytes directly into `node`.
    absorb_range_one(&mut node, 0, CHUNK);
    node.absorb(&[3, 0, 0, 0, 0, 0, 0, 0]);

    let compute_leaf_range = |start_leaf: usize, end_leaf: usize, out_cvs: &mut [u8]| {
        let mut idx = start_leaf;
        while idx + 1 < end_leaf {
            let (s0, e0) = leaf_range(idx);
            let (s1, e1) = leaf_range(idx + 1);
            if e0 - s0 == CHUNK && e1 - s1 == CHUNK && e0 <= message.len() && e1 <= message.len() {
                let mut sx2 = SpongeX2::new(rate, 12);
                sx2.absorb_both(&message[s0..e0], &message[s1..e1]);
                sx2.finish(0x0b);
                let out_off = (idx - start_leaf) * cv_len;
                let (c0, c1) = out_cvs[out_off..out_off + 2 * cv_len].split_at_mut(cv_len);
                sx2.squeeze_both(c0, c1);
                idx += 2;
                continue;
            }
            break;
        }
        while idx < end_leaf {
            let (s, e) = leaf_range(idx);
            let mut leaf = Sponge::new(rate, 12);
            absorb_range_one(&mut leaf, s, e);
            leaf.finish(0x0b);
            let out_off = (idx - start_leaf) * cv_len;
            leaf.squeeze(&mut out_cvs[out_off..out_off + cv_len]);
            idx += 1;
        }
    };

    let mut all_cvs = vec![0u8; num_leaves * cv_len];
    let n_threads = if num_leaves >= 64 {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(num_leaves / 16).min(8)
    } else {
        1
    };
    if n_threads > 1 {
        let leaves_per_thread = num_leaves.div_ceil(n_threads);
        std::thread::scope(|scope| {
            let mut rest = all_cvs.as_mut_slice();
            let mut start_leaf = 0usize;
            while start_leaf < num_leaves {
                let count = (num_leaves - start_leaf).min(leaves_per_thread);
                let (chunk, next) = rest.split_at_mut(count * cv_len);
                rest = next;
                let end_leaf = start_leaf + count;
                if end_leaf == num_leaves {
                    compute_leaf_range(start_leaf, end_leaf, chunk);
                } else {
                    let s = start_leaf;
                    scope.spawn(move || compute_leaf_range(s, end_leaf, chunk));
                }
                start_leaf = end_leaf;
            }
        });
    } else {
        compute_leaf_range(0, num_leaves, &mut all_cvs);
    }
    node.absorb(&all_cvs);

    let mut count_buf = [0u8; 9];
    node.absorb(length_encode(num_leaves, &mut count_buf));
    node.absorb(&[0xff, 0xff]);
    node.output(0x06, length)
}

/// Digest or MAC of `data`, `length` bytes for the extendable-output functions. `first` and `second`
/// are the cSHAKE function name and customization, the KT customization (`first`), or the KMAC key
/// and customization; `domain` is TurboSHAKE's separation byte. None for an unknown algorithm.
pub(super) fn compute(
    name: &str,
    data: &[u8],
    length: usize,
    first: &[u8],
    second: &[u8],
    domain: u8,
) -> Option<Vec<u8>> {
    Some(match name {
        "SHA3-256" | "SHA3-384" | "SHA3-512" => {
            let bytes: usize = name[5..].parse::<usize>().ok()? / 8;
            let mut sponge = Sponge::new(200 - 2 * bytes, 24);
            sponge.absorb(data);
            sponge.output(0x06, bytes)
        }
        "cSHAKE128" | "cSHAKE256" => {
            let (mut sponge, suffix) = cshake(name[6..].parse().ok()?, first, second);
            sponge.absorb(data);
            sponge.output(suffix, length)
        }
        "TurboSHAKE128" | "TurboSHAKE256" => turboshake(name[10..].parse().ok()?, data, domain, length),
        "KT128" | "KT256" => kangaroo_twelve(name[2..].parse().ok()?, data, first, length),
        "KMAC128" | "KMAC256" => {
            let (mut sponge, suffix) = cshake(name[4..].parse().ok()?, b"KMAC", second);
            absorb_bytepad_strings(&mut sponge, &[first]);
            sponge.absorb(data);
            let mut rbuf = [0u8; 9];
            sponge.absorb(right_encode(length * 8, &mut rbuf));
            sponge.output(suffix, length)
        }
        _ => return None,
    })
}

/// Whether two MACs are equal, without stopping at the first difference.
pub(super) fn equal(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn sha3_and_shake_known_answers() {
        assert_eq!(
            hex(&compute("SHA3-256", b"abc", 0, &[], &[], 0).unwrap()),
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
        assert_eq!(
            hex(&compute("SHA3-512", b"", 0, &[], &[], 0).unwrap()),
            "a69f73cca23a9ac5c8b567dc185a756e97c982164fe25859e0d1dcc1475c80a615b2123af1f5f94c11e3e9402c3ac558f500199d95b6d3e301758586281dcd26"
        );
        // cSHAKE with no name and no customization is SHAKE128, whose empty-input output starts 7f9c2ba4.
        assert_eq!(
            hex(&compute("cSHAKE128", b"", 16, &[], &[], 0).unwrap()),
            "7f9c2ba4e88f827d616045507605853e"
        );
    }

    #[test]
    fn sp800_185_samples() {
        // cSHAKE128 sample 1: data 00 01 02 03, N = "", S = "Email Signature", 256 bits.
        assert_eq!(
            hex(&compute("cSHAKE128", &[0, 1, 2, 3], 32, b"", b"Email Signature", 0).unwrap()),
            "c1c36925b6409a04f1b504fcbca9d82b4017277cb5ed2b2065fc1d3814d5aaf5"
        );
        // KMAC128 sample 1: key 40..5f, data 00 01 02 03, no customization, 256 bits.
        let key: Vec<u8> = (0x40..0x60).collect();
        let mac = compute("KMAC128", &[0, 1, 2, 3], 32, &key, b"", 0).unwrap();
        assert_eq!(hex(&mac), "e5780b0d3ea6f7d3a429c5706aa43a00fadbd7d49628839e3187243f456ee14e");
        assert!(equal(&mac, &mac) && !equal(&mac, &mac[1..]));
    }

    #[test]
    fn rfc_9861_vectors() {
        assert_eq!(
            hex(&compute("TurboSHAKE128", b"", 32, &[], &[], 0x1f).unwrap()),
            "1e415f1c5983aff2169217277d17bb538cd945a397ddec541f1ce41af2c1b74c"
        );
        assert_eq!(
            hex(&compute("KT128", b"", 32, b"", &[], 0).unwrap()),
            "1ac2d450fc3b4205d19da7bfca1b37513c0803577ac7167f06fe2ce1f0ef39e5"
        );
        // 8192 bytes of the 00..FA pattern is the first input that needs a second node.
        assert_eq!(
            hex(&compute("KT128", &pattern(8192), 32, b"", &[], 0).unwrap()),
            "48f256f6772f9edfb6a8b661ec92dc93b95ebd05a08a17b39ae3490870c926c3"
        );
    }
}
