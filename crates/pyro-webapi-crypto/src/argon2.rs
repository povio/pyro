//! Argon2d, Argon2i and Argon2id (RFC 9106) and BLAKE2b (RFC 7693) for Web Crypto.

use super::operation_error;
use crypto_bigint::zeroize::Zeroize;
use pyro_js::JsResult;

const BLAKE2B_IV: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

const SIGMA: [[usize; 16]; 12] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
];

#[inline]
fn blake2b_g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

fn blake2b_compress(h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool) {
    let mut m = [0u64; 16];
    for i in 0..16 {
        m[i] = u64::from_le_bytes(block[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    }
    let mut v = [0u64; 16];
    v[..8].copy_from_slice(h);
    v[8..].copy_from_slice(&BLAKE2B_IV);
    v[12] ^= t as u64;
    v[13] ^= (t >> 64) as u64;
    if last {
        v[14] = !v[14];
    }
    for s in &SIGMA {
        blake2b_g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
        blake2b_g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
        blake2b_g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
        blake2b_g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
        blake2b_g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
        blake2b_g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
        blake2b_g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
        blake2b_g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
    }
    for i in 0..8 {
        h[i] ^= v[i] ^ v[i + 8];
    }
}

fn blake2b(outlen: usize, input: &[u8]) -> Vec<u8> {
    debug_assert!((1..=64).contains(&outlen));
    let mut h = BLAKE2B_IV;
    h[0] ^= 0x0101_0000 ^ (outlen as u64);
    if input.is_empty() {
        blake2b_compress(&mut h, &[0u8; 128], 0, true);
    } else {
        let mut offset = 0usize;
        let mut t = 0u128;
        while input.len() - offset > 128 {
            let block: &[u8; 128] = input[offset..offset + 128].try_into().expect("128 bytes");
            t += 128;
            blake2b_compress(&mut h, block, t, false);
            offset += 128;
        }
        let rem = &input[offset..];
        let mut last_block = [0u8; 128];
        last_block[..rem.len()].copy_from_slice(rem);
        t += rem.len() as u128;
        blake2b_compress(&mut h, &last_block, t, true);
    }
    let mut out = Vec::with_capacity(outlen);
    for word in &h {
        let bytes = word.to_le_bytes();
        let take = (outlen - out.len()).min(8);
        out.extend_from_slice(&bytes[..take]);
        if out.len() == outlen {
            break;
        }
    }
    out
}

/// Variable-length hash H'(X, T) from RFC 9106 Section 3.3.
fn blake2b_long(outlen: usize, input: &[u8]) -> Vec<u8> {
    let mut seeded = Vec::with_capacity(4 + input.len());
    seeded.extend_from_slice(&(outlen as u32).to_le_bytes());
    seeded.extend_from_slice(input);
    if outlen <= 64 {
        return blake2b(outlen, &seeded);
    }
    let mut out = Vec::with_capacity(outlen);
    let mut v = blake2b(64, &seeded);
    out.extend_from_slice(&v[..32]);
    let mut remaining = outlen - 32;
    while remaining > 64 {
        v = blake2b(64, &v);
        out.extend_from_slice(&v[..32]);
        remaining -= 32;
    }
    let tail = blake2b(remaining, &v);
    out.extend_from_slice(&tail);
    out
}

#[cfg(any(not(target_arch = "aarch64"), test))]
#[inline]
fn blamka_g(a: u64, b: u64) -> u64 {
    let mul = (a & 0xffff_ffff).wrapping_mul(b & 0xffff_ffff);
    a.wrapping_add(b).wrapping_add(mul.wrapping_mul(2))
}

#[cfg(any(not(target_arch = "aarch64"), test))]
macro_rules! g_round {
    ($v:expr, $i0:expr, $i1:expr, $i2:expr, $i3:expr) => {{
        $v[$i0] = blamka_g($v[$i0], $v[$i1]);
        $v[$i3] = ($v[$i3] ^ $v[$i0]).rotate_right(32);
        $v[$i2] = blamka_g($v[$i2], $v[$i3]);
        $v[$i1] = ($v[$i1] ^ $v[$i2]).rotate_right(24);
        $v[$i0] = blamka_g($v[$i0], $v[$i1]);
        $v[$i3] = ($v[$i3] ^ $v[$i0]).rotate_right(16);
        $v[$i2] = blamka_g($v[$i2], $v[$i3]);
        $v[$i1] = ($v[$i1] ^ $v[$i2]).rotate_right(63);
    }};
}

#[cfg(any(not(target_arch = "aarch64"), test))]
fn permute_16(v: &mut [u64; 16]) {
    g_round!(v, 0, 4, 8, 12);
    g_round!(v, 1, 5, 9, 13);
    g_round!(v, 2, 6, 10, 14);
    g_round!(v, 3, 7, 11, 15);
    g_round!(v, 0, 5, 10, 15);
    g_round!(v, 1, 6, 11, 12);
    g_round!(v, 2, 7, 8, 13);
    g_round!(v, 3, 4, 9, 14);
}

type Block = [u64; 128];

fn compress_into(x: &Block, y: &Block, out: &mut Block, xor_out: bool) {
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: NEON is mandatory on aarch64.
        unsafe { compress_into_neon(x, y, out, xor_out) };
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        compress_into_scalar(x, y, out, xor_out);
    }
}

#[cfg(any(not(target_arch = "aarch64"), test))]
fn compress_into_scalar(x: &Block, y: &Block, out: &mut Block, xor_out: bool) {
    let mut r = [0u64; 128];
    for i in 0..128 {
        r[i] = x[i] ^ y[i];
    }
    let mut z = r;
    for row in 0..8 {
        let base = row * 16;
        let v: &mut [u64; 16] = (&mut z[base..base + 16]).try_into().expect("16 words");
        permute_16(v);
    }
    for col in 0..8 {
        let mut v = [0u64; 16];
        for r_idx in 0..8 {
            v[r_idx * 2] = z[col * 2 + r_idx * 16];
            v[r_idx * 2 + 1] = z[col * 2 + r_idx * 16 + 1];
        }
        permute_16(&mut v);
        for r_idx in 0..8 {
            z[col * 2 + r_idx * 16] = v[r_idx * 2];
            z[col * 2 + r_idx * 16 + 1] = v[r_idx * 2 + 1];
        }
    }
    if xor_out {
        for i in 0..128 {
            out[i] ^= r[i] ^ z[i];
        }
    } else {
        for i in 0..128 {
            out[i] = r[i] ^ z[i];
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn compress_into_neon(x: &Block, y: &Block, out: &mut Block, xor_out: bool) {
    use std::arch::aarch64::*;

    #[inline(always)]
    unsafe fn blamka_g_vec(a: uint64x2_t, b: uint64x2_t) -> uint64x2_t {
        unsafe {
            let mul = vmull_u32(vmovn_u64(a), vmovn_u64(b));
            vaddq_u64(vaddq_u64(a, b), vshlq_n_u64::<1>(mul))
        }
    }

    #[inline(always)]
    unsafe fn rotr32(v: uint64x2_t) -> uint64x2_t {
        unsafe { vreinterpretq_u64_u32(vrev64q_u32(vreinterpretq_u32_u64(v))) }
    }

    #[inline(always)]
    unsafe fn rotr24(v: uint64x2_t) -> uint64x2_t {
        unsafe {
            // Byte-rotate right by 3 bytes within each 64-bit lane via single-cycle TBL.
            const IDX: [u8; 16] = [3, 4, 5, 6, 7, 0, 1, 2, 11, 12, 13, 14, 15, 8, 9, 10];
            vreinterpretq_u64_u8(vqtbl1q_u8(vreinterpretq_u8_u64(v), vld1q_u8(IDX.as_ptr())))
        }
    }

    #[inline(always)]
    unsafe fn rotr16(v: uint64x2_t) -> uint64x2_t {
        unsafe {
            // Byte-rotate right by 2 bytes within each 64-bit lane via single-cycle TBL.
            const IDX: [u8; 16] = [2, 3, 4, 5, 6, 7, 0, 1, 10, 11, 12, 13, 14, 15, 8, 9];
            vreinterpretq_u64_u8(vqtbl1q_u8(vreinterpretq_u8_u64(v), vld1q_u8(IDX.as_ptr())))
        }
    }

    #[inline(always)]
    unsafe fn rotr63(v: uint64x2_t) -> uint64x2_t {
        unsafe { vsriq_n_u64::<63>(vaddq_u64(v, v), v) }
    }

    #[inline(always)]
    unsafe fn g_round_vec(a: &mut uint64x2_t, b: &mut uint64x2_t, c: &mut uint64x2_t, d: &mut uint64x2_t) {
        unsafe {
            *a = blamka_g_vec(*a, *b);
            *d = rotr32(veorq_u64(*d, *a));
            *c = blamka_g_vec(*c, *d);
            *b = rotr24(veorq_u64(*b, *c));
            *a = blamka_g_vec(*a, *b);
            *d = rotr16(veorq_u64(*d, *a));
            *c = blamka_g_vec(*c, *d);
            *b = rotr63(veorq_u64(*b, *c));
        }
    }

    #[inline(always)]
    unsafe fn permute_8x2(
        a0: &mut uint64x2_t,
        a1: &mut uint64x2_t,
        b0: &mut uint64x2_t,
        b1: &mut uint64x2_t,
        c0: &mut uint64x2_t,
        c1: &mut uint64x2_t,
        d0: &mut uint64x2_t,
        d1: &mut uint64x2_t,
    ) {
        unsafe {
            g_round_vec(a0, b0, c0, d0);
            g_round_vec(a1, b1, c1, d1);

            let mut rb0 = vextq_u64::<1>(*b0, *b1);
            let mut rb1 = vextq_u64::<1>(*b1, *b0);
            let mut rc0 = *c1;
            let mut rc1 = *c0;
            let mut rd0 = vextq_u64::<1>(*d1, *d0);
            let mut rd1 = vextq_u64::<1>(*d0, *d1);

            g_round_vec(a0, &mut rb0, &mut rc0, &mut rd0);
            g_round_vec(a1, &mut rb1, &mut rc1, &mut rd1);

            *b0 = vextq_u64::<1>(rb1, rb0);
            *b1 = vextq_u64::<1>(rb0, rb1);
            *c0 = rc1;
            *c1 = rc0;
            *d0 = vextq_u64::<1>(rd0, rd1);
            *d1 = vextq_u64::<1>(rd1, rd0);
        }
    }

    unsafe {
        let mut r = [vdupq_n_u64(0); 64];
        let mut z = [vdupq_n_u64(0); 64];
        for i in 0..64 {
            let vx = vld1q_u64(x.as_ptr().add(i * 2));
            let vy = vld1q_u64(y.as_ptr().add(i * 2));
            let vr = veorq_u64(vx, vy);
            r[i] = vr;
            z[i] = vr;
        }
        for row in 0..8 {
            let base = row * 8;
            let (mut a0, mut a1, mut b0, mut b1, mut c0, mut c1, mut d0, mut d1) = (
                z[base],
                z[base + 1],
                z[base + 2],
                z[base + 3],
                z[base + 4],
                z[base + 5],
                z[base + 6],
                z[base + 7],
            );
            permute_8x2(&mut a0, &mut a1, &mut b0, &mut b1, &mut c0, &mut c1, &mut d0, &mut d1);
            z[base] = a0;
            z[base + 1] = a1;
            z[base + 2] = b0;
            z[base + 3] = b1;
            z[base + 4] = c0;
            z[base + 5] = c1;
            z[base + 6] = d0;
            z[base + 7] = d1;
        }
        for col in 0..8 {
            let (mut a0, mut a1, mut b0, mut b1, mut c0, mut c1, mut d0, mut d1) = (
                z[col],
                z[col + 8],
                z[col + 16],
                z[col + 24],
                z[col + 32],
                z[col + 40],
                z[col + 48],
                z[col + 56],
            );
            permute_8x2(&mut a0, &mut a1, &mut b0, &mut b1, &mut c0, &mut c1, &mut d0, &mut d1);
            z[col] = a0;
            z[col + 8] = a1;
            z[col + 16] = b0;
            z[col + 24] = b1;
            z[col + 32] = c0;
            z[col + 40] = c1;
            z[col + 48] = d0;
            z[col + 56] = d1;
        }
        if xor_out {
            for i in 0..64 {
                let p = out.as_mut_ptr().add(i * 2);
                let prev = vld1q_u64(p);
                vst1q_u64(p, veorq_u64(prev, veorq_u64(r[i], z[i])));
            }
        } else {
            for i in 0..64 {
                let p = out.as_mut_ptr().add(i * 2);
                vst1q_u64(p, veorq_u64(r[i], z[i]));
            }
        }
    }
}

fn compress(x: &Block, y: &Block) -> Block {
    let mut out = [0u64; 128];
    compress_into(x, y, &mut out, false);
    out
}

fn bytes_to_block(bytes: &[u8]) -> Block {
    let mut block = [0u64; 128];
    for (i, word) in block.iter_mut().enumerate() {
        *word = u64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
    }
    block
}

fn block_to_bytes(block: &Block) -> [u8; 1024] {
    let mut out = [0u8; 1024];
    for (i, &word) in block.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    Argon2d = 0,
    Argon2i = 1,
    Argon2id = 2,
}

impl Variant {
    fn parse(name: &str) -> JsResult<Self> {
        match name {
            "Argon2d" => Ok(Variant::Argon2d),
            "Argon2i" => Ok(Variant::Argon2i),
            "Argon2id" => Ok(Variant::Argon2id),
            _ => Err(operation_error(format!("Unsupported Argon2 variant '{name}'"))),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn derive(
    name: &str,
    password: &[u8],
    nonce: &[u8],
    parallelism: u32,
    memory: u32,
    passes: u32,
    version: u32,
    secret: &[u8],
    associated_data: &[u8],
    out_len: usize,
) -> JsResult<Vec<u8>> {
    let variant = Variant::parse(name)?;
    if version != 0x13 {
        return Err(operation_error("Unsupported Argon2 version"));
    }
    if parallelism == 0 || parallelism > 0x00ff_ffff {
        return Err(operation_error("The Argon2 parallelism is out of range"));
    }
    if passes == 0 {
        return Err(operation_error("The Argon2 passes must not be zero"));
    }
    if memory < 8 * parallelism {
        return Err(operation_error("The Argon2 memory must be at least 8 * parallelism"));
    }
    if memory > 1 << 20 {
        return Err(operation_error("The Argon2 memory limit is too large"));
    }
    if out_len < 4 {
        return Err(operation_error("The Argon2 output length must be at least 4 bytes"));
    }

    let p = parallelism as usize;
    let segment_length = (memory as usize) / (4 * p);
    let lane_length = 4 * segment_length;
    let memory_blocks = lane_length * p;

    let mut h0_input = Vec::with_capacity(
        40 + password.len() + nonce.len() + secret.len() + associated_data.len(),
    );
    h0_input.extend_from_slice(&parallelism.to_le_bytes());
    h0_input.extend_from_slice(&(out_len as u32).to_le_bytes());
    h0_input.extend_from_slice(&memory.to_le_bytes());
    h0_input.extend_from_slice(&passes.to_le_bytes());
    h0_input.extend_from_slice(&version.to_le_bytes());
    h0_input.extend_from_slice(&(variant as u32).to_le_bytes());
    let append_bytes = |buf: &mut Vec<u8>, s: &[u8]| {
        buf.extend_from_slice(&(s.len() as u32).to_le_bytes());
        buf.extend_from_slice(s);
    };
    append_bytes(&mut h0_input, password);
    append_bytes(&mut h0_input, nonce);
    append_bytes(&mut h0_input, secret);
    append_bytes(&mut h0_input, associated_data);

    let h0 = blake2b(64, &h0_input);
    h0_input.zeroize();

    let mut blocks = vec![[0u64; 128]; memory_blocks];
    let mut seed = Vec::with_capacity(72);
    for lane in 0..p {
        for idx in 0u32..2 {
            seed.clear();
            seed.extend_from_slice(&h0);
            seed.extend_from_slice(&idx.to_le_bytes());
            seed.extend_from_slice(&(lane as u32).to_le_bytes());
            let initial = blake2b_long(1024, &seed);
            blocks[lane * lane_length + idx as usize] = bytes_to_block(&initial);
        }
    }

    struct SharedBlocks(*mut Block);
    // SAFETY: Within each Argon2 slice, each lane `l` writes only to its own current segment
    // `[l * lane_length + slice * segment_length .. + segment_length]` and reads only from
    // earlier slices (of any lane) or earlier indices of its own lane.
    unsafe impl Send for SharedBlocks {}
    unsafe impl Sync for SharedBlocks {}

    #[allow(clippy::too_many_arguments)]
    unsafe fn fill_lane_segment(
        blocks_ptr: *mut Block,
        p: usize,
        segment_length: usize,
        lane_length: usize,
        memory_blocks: usize,
        passes: u32,
        variant: Variant,
        pass: u32,
        slice: usize,
        lane: usize,
        data_independent: bool,
        starting_index: usize,
    ) {
        let zero = [0u64; 128];
        let mut addr_counter = 0u64;
        let mut addr_block = [0u64; 128];
        let mut addr_batch = usize::MAX;
        for index in starting_index..segment_length {
            let curr_offset = lane * lane_length + slice * segment_length + index;
            let prev_offset = if curr_offset.is_multiple_of(lane_length) {
                curr_offset + lane_length - 1
            } else {
                curr_offset - 1
            };

            let (j1, j2) = if data_independent {
                let batch = index / 128;
                if batch != addr_batch {
                    addr_counter += 1;
                    let mut input_block = [0u64; 128];
                    input_block[0] = pass as u64;
                    input_block[1] = lane as u64;
                    input_block[2] = slice as u64;
                    input_block[3] = memory_blocks as u64;
                    input_block[4] = passes as u64;
                    input_block[5] = variant as u64;
                    input_block[6] = addr_counter;
                    let inner = compress(&zero, &input_block);
                    addr_block = compress(&zero, &inner);
                    addr_batch = batch;
                }
                let w = addr_block[index % 128];
                ((w & 0xffff_ffff) as u32, (w >> 32) as u32)
            } else {
                // SAFETY: `prev_offset` is in the same lane (already written) or prior slice.
                let w = unsafe { (*blocks_ptr.add(prev_offset))[0] };
                ((w & 0xffff_ffff) as u32, (w >> 32) as u32)
            };

            let ref_lane = if pass == 0 && slice == 0 { lane } else { (j2 as usize) % p };
            let ref_area = if pass == 0 {
                if slice == 0 {
                    index - 1
                } else if ref_lane == lane {
                    slice * segment_length + index - 1
                } else {
                    slice * segment_length - usize::from(index == 0)
                }
            } else if ref_lane == lane {
                lane_length - segment_length + index - 1
            } else {
                lane_length - segment_length - usize::from(index == 0)
            };

            let x = ((j1 as u64) * (j1 as u64)) >> 32;
            let y = ((ref_area as u64) * x) >> 32;
            let rel_pos = (ref_area as u64) - 1 - y;
            let start_pos = if pass == 0 || slice == 3 { 0 } else { (slice + 1) * segment_length };
            let ref_index = (start_pos + rel_pos as usize) % lane_length;
            let ref_offset = ref_lane * lane_length + ref_index;

            // SAFETY: `prev_offset` and `ref_offset` are disjoint from `curr_offset` and from all other
            // lanes' active segments.
            unsafe {
                let prev = &*blocks_ptr.add(prev_offset);
                let ref_b = &*blocks_ptr.add(ref_offset);
                let curr = &mut *blocks_ptr.add(curr_offset);
                compress_into(prev, ref_b, curr, pass != 0);
            }
        }
    }

    let max_threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let parallel = p > 1 && p <= max_threads && segment_length >= 64;
    let shared = SharedBlocks(blocks.as_mut_ptr());
    let run_lane_all_passes = |lane: usize, barrier: Option<&std::sync::Barrier>| {
        for pass in 0..passes {
            for slice in 0..4usize {
                let data_independent =
                    variant == Variant::Argon2i || (variant == Variant::Argon2id && pass == 0 && slice < 2);
                let starting_index = if pass == 0 && slice == 0 { 2 } else { 0 };
                unsafe {
                    fill_lane_segment(
                        shared.0,
                        p,
                        segment_length,
                        lane_length,
                        memory_blocks,
                        passes,
                        variant,
                        pass,
                        slice,
                        lane,
                        data_independent,
                        starting_index,
                    );
                }
                if let Some(b) = barrier {
                    b.wait();
                }
            }
        }
    };
    if parallel {
        let barrier = std::sync::Barrier::new(p);
        let ptr = &shared;
        std::thread::scope(|scope| {
            for lane in 1..p {
                let barrier = &barrier;
                scope.spawn(move || {
                    for pass in 0..passes {
                        for slice in 0..4usize {
                            let data_independent =
                                variant == Variant::Argon2i || (variant == Variant::Argon2id && pass == 0 && slice < 2);
                            let starting_index = if pass == 0 && slice == 0 { 2 } else { 0 };
                            unsafe {
                                fill_lane_segment(
                                    ptr.0,
                                    p,
                                    segment_length,
                                    lane_length,
                                    memory_blocks,
                                    passes,
                                    variant,
                                    pass,
                                    slice,
                                    lane,
                                    data_independent,
                                    starting_index,
                                );
                            }
                            barrier.wait();
                        }
                    }
                });
            }
            run_lane_all_passes(0, Some(&barrier));
        });
    } else {
        for pass in 0..passes {
            for slice in 0..4usize {
                let data_independent =
                    variant == Variant::Argon2i || (variant == Variant::Argon2id && pass == 0 && slice < 2);
                let starting_index = if pass == 0 && slice == 0 { 2 } else { 0 };
                for lane in 0..p {
                    unsafe {
                        fill_lane_segment(
                            shared.0,
                            p,
                            segment_length,
                            lane_length,
                            memory_blocks,
                            passes,
                            variant,
                            pass,
                            slice,
                            lane,
                            data_independent,
                            starting_index,
                        );
                    }
                }
            }
        }
    }

    let mut final_block = blocks[lane_length - 1];
    for lane in 1..p {
        let tail = &blocks[lane * lane_length + lane_length - 1];
        for k in 0..128 {
            final_block[k] ^= tail[k];
        }
    }
    let mut final_bytes = block_to_bytes(&final_block);
    let out = blake2b_long(out_len, &final_bytes);
    final_bytes.zeroize();
    for b in &mut blocks {
        b.zeroize();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_9106_test_vectors() {
        let password = [0x01u8; 32];
        let nonce = [0x02u8; 16];
        let secret = [0x03u8; 8];
        let ad = [0x04u8; 12];

        assert_eq!(
            derive("Argon2d", &password, &nonce, 4, 32, 3, 0x13, &secret, &ad, 32).unwrap(),
            [
                0x51, 0x2b, 0x39, 0x1b, 0x6f, 0x11, 0x62, 0x97, 0x53, 0x71, 0xd3, 0x09,
                0x19, 0x73, 0x42, 0x94, 0xf8, 0x68, 0xe3, 0xbe, 0x39, 0x84, 0xf3, 0xc1,
                0xa1, 0x3a, 0x4d, 0xb9, 0xfa, 0xbe, 0x4a, 0xcb,
            ]
        );
        assert_eq!(
            derive("Argon2i", &password, &nonce, 4, 32, 3, 0x13, &secret, &ad, 32).unwrap(),
            [
                0xc8, 0x14, 0xd9, 0xd1, 0xdc, 0x7f, 0x37, 0xaa, 0x13, 0xf0, 0xd7, 0x7f,
                0x24, 0x94, 0xbd, 0xa1, 0xc8, 0xde, 0x6b, 0x01, 0x6d, 0xd3, 0x88, 0xd2,
                0x99, 0x52, 0xa4, 0xc4, 0x67, 0x2b, 0x6c, 0xe8,
            ]
        );
        assert_eq!(
            derive("Argon2id", &password, &nonce, 4, 32, 3, 0x13, &secret, &ad, 32).unwrap(),
            [
                0x0d, 0x64, 0x0d, 0xf5, 0x8d, 0x78, 0x76, 0x6c, 0x08, 0xc0, 0x37, 0xa3,
                0x4a, 0x8b, 0x53, 0xc9, 0xd0, 0x1e, 0xf0, 0x45, 0x2d, 0x75, 0xb6, 0x5e,
                0xb5, 0x25, 0x20, 0xe9, 0x6b, 0x01, 0xe6, 0x59,
            ]
        );
    }

    #[test]
    fn argon2_rejects_invalid_params() {
        let p = [1u8; 8];
        let n = [2u8; 16];
        assert!(derive("Argon2id", &p, &n, 0, 32, 3, 0x13, &[], &[], 32).is_err());
        assert!(derive("Argon2id", &p, &n, 4, 31, 3, 0x13, &[], &[], 32).is_err());
        assert!(derive("Argon2id", &p, &n, 4, 32, 0, 0x13, &[], &[], 32).is_err());
        assert!(derive("Argon2id", &p, &n, 4, 32, 3, 0x10, &[], &[], 32).is_err());
        assert!(derive("Argon2id", &p, &n, 4, 32, 3, 0x13, &[], &[], 3).is_err());
    }

    #[cfg(target_arch = "aarch64")]
    #[test]
    fn neon_compress_matches_scalar() {
        let mut x = [0u64; 128];
        let mut y = [0u64; 128];
        for i in 0..128 {
            x[i] = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(1);
            y[i] = (i as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9).wrapping_add(3);
        }
        for xor_out in [false, true] {
            let mut out_scalar = [42u64; 128];
            let mut out_neon = [42u64; 128];
            compress_into_scalar(&x, &y, &mut out_scalar, xor_out);
            unsafe { compress_into_neon(&x, &y, &mut out_neon, xor_out) };
            assert_eq!(out_neon, out_scalar);
        }
    }
}
