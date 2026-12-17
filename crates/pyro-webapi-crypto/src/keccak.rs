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
mod arm_sha3 {
    use super::RC;
    use core::arch::aarch64::*;

    #[inline]
    pub(super) fn is_available() -> bool {
        std::arch::is_aarch64_feature_detected!("sha3")
    }

    #[target_feature(enable = "sha3")]
    pub(super) unsafe fn keccak_p_x2(a: &mut [uint64x2_t; 25], rounds: usize) {
        let [
            mut a00, mut a01, mut a02, mut a03, mut a04,
            mut a05, mut a06, mut a07, mut a08, mut a09,
            mut a10, mut a11, mut a12, mut a13, mut a14,
            mut a15, mut a16, mut a17, mut a18, mut a19,
            mut a20, mut a21, mut a22, mut a23, mut a24,
        ] = *a;

        for &rc in &RC[24 - rounds..] {
            // Theta using EOR3 + RAX1
            let c0 = veor3q_u64(veor3q_u64(a00, a05, a10), a15, a20);
            let c1 = veor3q_u64(veor3q_u64(a01, a06, a11), a16, a21);
            let c2 = veor3q_u64(veor3q_u64(a02, a07, a12), a17, a22);
            let c3 = veor3q_u64(veor3q_u64(a03, a08, a13), a18, a23);
            let c4 = veor3q_u64(veor3q_u64(a04, a09, a14), a19, a24);

            let d0 = vrax1q_u64(c4, c1);
            let d1 = vrax1q_u64(c0, c2);
            let d2 = vrax1q_u64(c1, c3);
            let d3 = vrax1q_u64(c2, c4);
            let d4 = vrax1q_u64(c3, c0);

            // Rho + Pi fused with Theta XOR via XAR (rotate_left(k) == rotate_right(64 - k))
            let b00 = veorq_u64(a00, d0);
            let b10 = vxarq_u64::<63>(a01, d1);
            let b20 = vxarq_u64::<2>(a02, d2);
            let b05 = vxarq_u64::<36>(a03, d3);
            let b15 = vxarq_u64::<37>(a04, d4);

            let b16 = vxarq_u64::<28>(a05, d0);
            let b01 = vxarq_u64::<20>(a06, d1);
            let b11 = vxarq_u64::<58>(a07, d2);
            let b21 = vxarq_u64::<9>(a08, d3);
            let b06 = vxarq_u64::<44>(a09, d4);

            let b07 = vxarq_u64::<61>(a10, d0);
            let b17 = vxarq_u64::<54>(a11, d1);
            let b02 = vxarq_u64::<21>(a12, d2);
            let b12 = vxarq_u64::<39>(a13, d3);
            let b22 = vxarq_u64::<25>(a14, d4);

            let b23 = vxarq_u64::<23>(a15, d0);
            let b08 = vxarq_u64::<19>(a16, d1);
            let b18 = vxarq_u64::<49>(a17, d2);
            let b03 = vxarq_u64::<43>(a18, d3);
            let b13 = vxarq_u64::<56>(a19, d4);

            let b14 = vxarq_u64::<46>(a20, d0);
            let b24 = vxarq_u64::<62>(a21, d1);
            let b09 = vxarq_u64::<3>(a22, d2);
            let b19 = vxarq_u64::<8>(a23, d3);
            let b04 = vxarq_u64::<50>(a24, d4);

            // Chi using BCAX(a, b, c) = a ^ (b & !c)
            a00 = veorq_u64(vbcaxq_u64(b00, b02, b01), vdupq_n_u64(rc));
            a01 = vbcaxq_u64(b01, b03, b02);
            a02 = vbcaxq_u64(b02, b04, b03);
            a03 = vbcaxq_u64(b03, b00, b04);
            a04 = vbcaxq_u64(b04, b01, b00);

            a05 = vbcaxq_u64(b05, b07, b06);
            a06 = vbcaxq_u64(b06, b08, b07);
            a07 = vbcaxq_u64(b07, b09, b08);
            a08 = vbcaxq_u64(b08, b05, b09);
            a09 = vbcaxq_u64(b09, b06, b05);

            a10 = vbcaxq_u64(b10, b12, b11);
            a11 = vbcaxq_u64(b11, b13, b12);
            a12 = vbcaxq_u64(b12, b14, b13);
            a13 = vbcaxq_u64(b13, b10, b14);
            a14 = vbcaxq_u64(b14, b11, b10);

            a15 = vbcaxq_u64(b15, b17, b16);
            a16 = vbcaxq_u64(b16, b18, b17);
            a17 = vbcaxq_u64(b17, b19, b18);
            a18 = vbcaxq_u64(b18, b15, b19);
            a19 = vbcaxq_u64(b19, b16, b15);

            a20 = vbcaxq_u64(b20, b22, b21);
            a21 = vbcaxq_u64(b21, b23, b22);
            a22 = vbcaxq_u64(b22, b24, b23);
            a23 = vbcaxq_u64(b23, b20, b24);
            a24 = vbcaxq_u64(b24, b21, b20);
        }

        *a = [
            a00, a01, a02, a03, a04,
            a05, a06, a07, a08, a09,
            a10, a11, a12, a13, a14,
            a15, a16, a17, a18, a19,
            a20, a21, a22, a23, a24,
        ];
    }
}

/// 2x-parallel Keccak-p[1600, rounds] over two independent states.
#[cfg(test)]
#[inline]
pub(super) fn keccak_p_x2(s0: &mut [u64; 25], s1: &mut [u64; 25], rounds: usize) {
    #[cfg(target_arch = "aarch64")]
    if arm_sha3::is_available() {
        use core::arch::aarch64::*;
        unsafe {
            let mut lanes = [vdupq_n_u64(0); 25];
            for i in 0..25 {
                let pair = [s0[i], s1[i]];
                lanes[i] = vld1q_u64(pair.as_ptr());
            }
            arm_sha3::keccak_p_x2(&mut lanes, rounds);
            for i in 0..25 {
                let mut pair = [0u64; 2];
                vst1q_u64(pair.as_mut_ptr(), lanes[i]);
                s0[i] = pair[0];
                s1[i] = pair[1];
            }
        }
        return;
    }
    keccak_p(s0, rounds);
    keccak_p(s1, rounds);
}

/// 2x-parallel Sponge for ML-DSA sampling (`ExpandA`, `ExpandS`, `ExpandMask`) and KT128/KT256 leaves.
/// Stores interleaved `[u64; 2]` pairs (`[lane0, lane1]`) per state word so ARMv8.2-SHA3 `keccak_p_x2`
/// loads/stores directly with zero scatter/gather repacking.
pub(super) struct SpongeX2 {
    lanes: [[u64; 2]; 25],
    rate: usize,
    rounds: usize,
    pos: usize,
}

impl SpongeX2 {
    pub(super) fn new(rate: usize, rounds: usize) -> Self {
        Self { lanes: [[0; 2]; 25], rate, rounds, pos: 0 }
    }

    pub(super) fn shake128() -> Self {
        Self::new(168, 24)
    }

    pub(super) fn shake256() -> Self {
        Self::new(136, 24)
    }

    #[inline]
    fn permute(&mut self) {
        #[cfg(target_arch = "aarch64")]
        if arm_sha3::is_available() {
            // SAFETY: `[u64; 2]` has identical size and representation to `uint64x2_t`, and we load/store via vld1q/vst1q.
            unsafe {
                let mut v = [core::arch::aarch64::vdupq_n_u64(0); 25];
                for i in 0..25 {
                    v[i] = core::arch::aarch64::vld1q_u64(self.lanes[i].as_ptr());
                }
                arm_sha3::keccak_p_x2(&mut v, self.rounds);
                for i in 0..25 {
                    core::arch::aarch64::vst1q_u64(self.lanes[i].as_mut_ptr(), v[i]);
                }
            }
            return;
        }
        let mut s0 = [0u64; 25];
        let mut s1 = [0u64; 25];
        for i in 0..25 {
            s0[i] = self.lanes[i][0];
            s1[i] = self.lanes[i][1];
        }
        keccak_p(&mut s0, self.rounds);
        keccak_p(&mut s1, self.rounds);
        for i in 0..25 {
            self.lanes[i] = [s0[i], s1[i]];
        }
    }

    /// Absorb identical prefix into both lanes (e.g., `rho`, `rho'`, `rho''`).
    pub(super) fn absorb_same(&mut self, mut data: &[u8]) {
        if self.pos == 0 {
            let rate = self.rate;
            while data.len() >= rate {
                let (block, rest) = data.split_at(rate);
                for (i, chunk) in block.chunks_exact(8).enumerate() {
                    let w = u64::from_le_bytes(chunk.try_into().expect("8 bytes"));
                    self.lanes[i][0] ^= w;
                    self.lanes[i][1] ^= w;
                }
                self.permute();
                data = rest;
            }
        }
        while !data.is_empty() {
            if self.pos.is_multiple_of(8) && data.len() >= 8 {
                let w = u64::from_le_bytes(data[..8].try_into().expect("8 bytes"));
                self.lanes[self.pos / 8][0] ^= w;
                self.lanes[self.pos / 8][1] ^= w;
                data = &data[8..];
                self.pos += 8;
            } else {
                let w = (data[0] as u64) << (8 * (self.pos % 8));
                self.lanes[self.pos / 8][0] ^= w;
                self.lanes[self.pos / 8][1] ^= w;
                data = &data[1..];
                self.pos += 1;
            }
            if self.pos == self.rate {
                self.permute();
                self.pos = 0;
            }
        }
    }

    /// Absorb equal-length slices into lanes 0 and 1 in lockstep.
    pub(super) fn absorb_pair(&mut self, mut d0: &[u8], mut d1: &[u8]) {
        debug_assert_eq!(d0.len(), d1.len());
        if self.pos == 0 {
            let rate = self.rate;
            while d0.len() >= rate {
                let (b0, r0) = d0.split_at(rate);
                let (b1, r1) = d1.split_at(rate);
                for i in 0..(rate / 8) {
                    let off = i * 8;
                    self.lanes[i][0] ^= u64::from_le_bytes(b0[off..off + 8].try_into().expect("8 bytes"));
                    self.lanes[i][1] ^= u64::from_le_bytes(b1[off..off + 8].try_into().expect("8 bytes"));
                }
                self.permute();
                d0 = r0;
                d1 = r1;
            }
        }
        while !d0.is_empty() {
            if self.pos.is_multiple_of(8) && d0.len() >= 8 {
                self.lanes[self.pos / 8][0] ^= u64::from_le_bytes(d0[..8].try_into().expect("8 bytes"));
                self.lanes[self.pos / 8][1] ^= u64::from_le_bytes(d1[..8].try_into().expect("8 bytes"));
                d0 = &d0[8..];
                d1 = &d1[8..];
                self.pos += 8;
            } else {
                let shift = 8 * (self.pos % 8);
                self.lanes[self.pos / 8][0] ^= (d0[0] as u64) << shift;
                self.lanes[self.pos / 8][1] ^= (d1[0] as u64) << shift;
                d0 = &d0[1..];
                d1 = &d1[1..];
                self.pos += 1;
            }
            if self.pos == self.rate {
                self.permute();
                self.pos = 0;
            }
        }
    }

    pub(super) fn finish(&mut self, domain: u8) {
        let d = (domain as u64) << (8 * (self.pos % 8));
        let end = 0x80u64 << (8 * ((self.rate - 1) % 8));
        self.lanes[self.pos / 8][0] ^= d;
        self.lanes[self.pos / 8][1] ^= d;
        self.lanes[(self.rate - 1) / 8][0] ^= end;
        self.lanes[(self.rate - 1) / 8][1] ^= end;
        self.permute();
        self.pos = 0;
    }

    pub(super) fn finish_shake(&mut self) {
        self.finish(0x1f);
    }

    /// Squeeze one full rate block from both states, advancing to the next block on the next call.
    pub(super) fn squeeze_block(&mut self, out0: &mut [u8], out1: &mut [u8]) {
        debug_assert_eq!(out0.len(), self.rate);
        debug_assert_eq!(out1.len(), self.rate);
        if self.pos == self.rate {
            self.permute();
            self.pos = 0;
        }
        for i in 0..(self.rate / 8) {
            let off = i * 8;
            out0[off..off + 8].copy_from_slice(&self.lanes[i][0].to_le_bytes());
            out1[off..off + 8].copy_from_slice(&self.lanes[i][1].to_le_bytes());
        }
        self.pos = self.rate;
    }

    pub(super) fn squeeze(&mut self, mut out0: &mut [u8], mut out1: &mut [u8]) {
        debug_assert_eq!(out0.len(), out1.len());
        while !out0.is_empty() {
            if self.pos == self.rate {
                self.permute();
                self.pos = 0;
            }
            if self.pos.is_multiple_of(8) && out0.len() >= 8 {
                let take = (self.rate - self.pos).min(out0.len()) & !7;
                let (dst0, r0) = out0.split_at_mut(take);
                let (dst1, r1) = out1.split_at_mut(take);
                let base = self.pos / 8;
                for i in 0..(take / 8) {
                    dst0[i * 8..i * 8 + 8].copy_from_slice(&self.lanes[base + i][0].to_le_bytes());
                    dst1[i * 8..i * 8 + 8].copy_from_slice(&self.lanes[base + i][1].to_le_bytes());
                }
                self.pos += take;
                out0 = r0;
                out1 = r1;
            } else {
                let take = (self.rate - self.pos).min(out0.len()).min(8 - (self.pos % 8));
                let l0 = self.lanes[self.pos / 8][0].to_le_bytes();
                let l1 = self.lanes[self.pos / 8][1].to_le_bytes();
                let off = self.pos % 8;
                out0[..take].copy_from_slice(&l0[off..off + take]);
                out1[..take].copy_from_slice(&l1[off..off + take]);
                self.pos += take;
                out0 = &mut out0[take..];
                out1 = &mut out1[take..];
            }
        }
    }
}

/// Keccak-p[1600, rounds]: the last `rounds` of Keccak-f's 24 rounds.
#[inline]
fn keccak_p(a: &mut [u64; 25], rounds: usize) {
    keccak_p_scalar(a, rounds);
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

#[derive(Clone)]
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

    pub(super) fn sha3_256() -> Sponge {
        Sponge::new(136, 24)
    }

    pub(super) fn sha3_512() -> Sponge {
        Sponge::new(72, 24)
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

    pub(super) fn finish_sha3(&mut self) {
        self.finish(0x06);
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
    let mut part_idx = 0usize;
    let mut part_off = 0usize;

    // Absorb the first 8192 bytes directly into `node`.
    let mut need = CHUNK;
    while need > 0 {
        let cur = &rem_parts[part_idx][part_off..];
        let take = cur.len().min(need);
        node.absorb(&cur[..take]);
        part_off += take;
        need -= take;
        if part_off == rem_parts[part_idx].len() {
            part_idx += 1;
            part_off = 0;
        }
    }
    node.absorb(&[3, 0, 0, 0, 0, 0, 0, 0]);

    let mut count = 0usize;
    let mut cv0 = [0u8; 64];
    let mut cv1 = [0u8; 64];
    let cv_len = bits / 4;

    // Fast path: full 8192-byte leaves directly from `message` processed 2 at a time via SpongeX2,
    // and multi-threaded across CPU cores for large inputs (>= 64 full leaves, i.e., >= 512 KiB).
    if part_idx == 0 {
        let full_msg_leaves = (message.len() - part_off) / CHUNK;
        let n_threads = if full_msg_leaves >= 64 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(full_msg_leaves / 16)
                .min(8)
        } else {
            1
        };
        if n_threads > 1 {
            let parallel_leaves = full_msg_leaves & !1; // even count so every worker uses SpongeX2
            let mut all_cvs = vec![0u8; parallel_leaves * cv_len];
            let base_off = part_off;
            let leaves_per_thread = (parallel_leaves / n_threads).max(2) & !1;
            let compute_range = |start_leaf: usize, end_leaf: usize, out_cvs: &mut [u8]| {
                let mut idx = start_leaf;
                while idx + 1 < end_leaf {
                    let off0 = base_off + idx * CHUNK;
                    let c0 = &message[off0..off0 + CHUNK];
                    let c1 = &message[off0 + CHUNK..off0 + 2 * CHUNK];
                    let mut leaves = SpongeX2::new(rate, 12);
                    leaves.absorb_pair(c0, c1);
                    leaves.finish(0x0b);
                    let out_off = (idx - start_leaf) * cv_len;
                    let (dst0, dst1) = out_cvs[out_off..out_off + 2 * cv_len].split_at_mut(cv_len);
                    leaves.squeeze(dst0, dst1);
                    idx += 2;
                }
            };
            std::thread::scope(|scope| {
                let mut rest = all_cvs.as_mut_slice();
                let mut start_leaf = 0usize;
                let mut spawned = 0usize;
                while start_leaf < parallel_leaves {
                    let rem = parallel_leaves - start_leaf;
                    let take = if spawned + 1 == n_threads { rem } else { rem.min(leaves_per_thread) };
                    let (chunk, next) = rest.split_at_mut(take * cv_len);
                    rest = next;
                    let end_leaf = start_leaf + take;
                    if end_leaf == parallel_leaves {
                        compute_range(start_leaf, end_leaf, chunk);
                    } else {
                        let s = start_leaf;
                        scope.spawn(move || compute_range(s, end_leaf, chunk));
                        spawned += 1;
                    }
                    start_leaf = end_leaf;
                }
            });
            node.absorb(&all_cvs);
            part_off += parallel_leaves * CHUNK;
            count += parallel_leaves;
        } else {
            while message.len() - part_off >= 2 * CHUNK {
                let c0 = &message[part_off..part_off + CHUNK];
                let c1 = &message[part_off + CHUNK..part_off + 2 * CHUNK];
                let mut leaves = SpongeX2::new(rate, 12);
                leaves.absorb_pair(c0, c1);
                leaves.finish(0x0b);
                leaves.squeeze(&mut cv0[..cv_len], &mut cv1[..cv_len]);
                node.absorb(&cv0[..cv_len]);
                node.absorb(&cv1[..cv_len]);
                part_off += 2 * CHUNK;
                count += 2;
            }
        }
        if part_off == message.len() {
            part_idx = 1;
            part_off = 0;
        }
    }

    while part_idx < rem_parts.len() {
        let mut leaf = Sponge::new(rate, 12);
        let mut leaf_need = CHUNK;
        while leaf_need > 0 && part_idx < rem_parts.len() {
            let cur = &rem_parts[part_idx][part_off..];
            let take = cur.len().min(leaf_need);
            leaf.absorb(&cur[..take]);
            part_off += take;
            leaf_need -= take;
            while part_idx < rem_parts.len() && part_off == rem_parts[part_idx].len() {
                part_idx += 1;
                part_off = 0;
            }
        }
        leaf.finish(0x0b);
        leaf.squeeze(&mut cv0[..cv_len]);
        node.absorb(&cv0[..cv_len]);
        count += 1;
    }

    let mut count_buf = [0u8; 9];
    node.absorb(length_encode(count, &mut count_buf));
    node.absorb(&[0xff, 0xff]);
    node.output(0x06, length)
}

/// Pre-absorbed KMAC prefix sponge (for empty customization, or any key/customization pair).
pub(super) struct CachedKmac {
    bits: usize,
    /// Sponge state after `cshake(bits, b"KMAC", customization)` + `absorb_bytepad_strings(&[key])`.
    base: Sponge,
    suffix: u8,
}

impl CachedKmac {
    pub(super) fn new(bits: usize, key: &[u8], customization: &[u8]) -> Self {
        let (mut sponge, suffix) = cshake(bits, b"KMAC", customization);
        absorb_bytepad_strings(&mut sponge, &[key]);
        Self { bits, base: sponge, suffix }
    }

    pub(super) fn matches(&self, bits: usize) -> bool {
        self.bits == bits
    }

    pub(super) fn compute(&self, data: &[u8], length: usize) -> Vec<u8> {
        let mut sponge = self.base.clone();
        sponge.absorb(data);
        let mut rbuf = [0u8; 9];
        sponge.absorb(right_encode(length * 8, &mut rbuf));
        sponge.output(self.suffix, length)
    }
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
        // 3 * 8192 + 50 bytes exercises SpongeX2 2-leaf batching path in KT128 and KT256.
        let big = pattern(3 * 8192 + 50);
        let mut s0 = [0u64; 25];
        let mut s1 = [0u64; 25];
        for i in 0..25 {
            s0[i] = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            s1[i] = (i as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
        let (mut r0, mut r1) = (s0, s1);
        keccak_p_scalar(&mut r0, 24);
        keccak_p_scalar(&mut r1, 24);
        let mut x1 = s0;
        keccak_p(&mut x1, 24);
        assert_eq!(x1, r0);
        keccak_p_x2(&mut s0, &mut s1, 24);
        assert_eq!(s0, r0);
        assert_eq!(s1, r1);
        let (mut r0, mut r1) = (s0, s1);
        keccak_p_scalar(&mut r0, 12);
        keccak_p_scalar(&mut r1, 12);
        let mut x1 = s0;
        keccak_p(&mut x1, 12);
        assert_eq!(x1, r0);
        keccak_p_x2(&mut s0, &mut s1, 12);
        assert_eq!(s0, r0);
        assert_eq!(s1, r1);
        assert_eq!(compute("KT128", &big, 32, b"", &[], 0).unwrap().len(), 32);
        assert_eq!(compute("KT256", &big, 64, b"cust", &[], 0).unwrap().len(), 64);
        let key: Vec<u8> = (0x40..0x60).collect();
        let cached = CachedKmac::new(128, &key, b"");
        assert_eq!(cached.compute(&big[..1024], 32), compute("KMAC128", &big[..1024], 32, &key, b"", 0).unwrap());

        // 67 * 8192 + 123 bytes exercises the multi-threaded >= 64 full-leaf path + odd trailing leaf + partial leaf.
        let huge = pattern(67 * 8192 + 123);
        let got = compute("KT128", &huge, 32, b"cust", &[], 0).unwrap();
        let mut expected_node = Sponge::new(168, 12);
        expected_node.absorb(&huge[..8192]);
        expected_node.absorb(&[3, 0, 0, 0, 0, 0, 0, 0]);
        let mut stream = Vec::with_capacity(huge.len() - 8192 + 5);
        stream.extend_from_slice(&huge[8192..]);
        stream.extend_from_slice(b"cust");
        let mut lb = [0u8; 9];
        stream.extend_from_slice(length_encode(4, &mut lb));
        let mut leaf_count = 0usize;
        for chunk in stream.chunks(8192) {
            let mut leaf = Sponge::new(168, 12);
            leaf.absorb(chunk);
            leaf.finish(0x0b);
            let mut cv = [0u8; 32];
            leaf.squeeze(&mut cv);
            expected_node.absorb(&cv);
            leaf_count += 1;
        }
        expected_node.absorb(length_encode(leaf_count, &mut lb));
        expected_node.absorb(&[0xff, 0xff]);
        assert_eq!(got, expected_node.output(0x06, 32));
    }
}
