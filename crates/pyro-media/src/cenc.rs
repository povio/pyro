//! Common Encryption (ISO/IEC 23001-7) sample decryption for fragmented MP4:
//! the four protection schemes `cenc` (AES-CTR), `cens` (AES-CTR, pattern),
//! `cbc1` (AES-CBC) and `cbcs` (AES-CBC, pattern), with whole-sample and
//! subsample encryption. The block cipher is the caller's (pyro-webapi already
//! depends on the `aes` crate), so this crate takes no new dependency: the
//! modes of operation are built here from single-block operations.

/// One AES-128 key schedule, applied to 16-byte blocks (single or batched for pipelined AES).
pub trait BlockCipher {
    fn encrypt_block(&self, block: &mut [u8; 16]);
    fn decrypt_block(&self, block: &mut [u8; 16]);

    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        for block in blocks {
            self.encrypt_block(block);
        }
    }

    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        for block in blocks {
            self.decrypt_block(block);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Cenc,
    Cens,
    Cbc1,
    Cbcs,
}

impl Scheme {
    pub fn from_fourcc(code: &[u8]) -> Option<Self> {
        match code {
            b"cenc" => Some(Self::Cenc),
            b"cens" => Some(Self::Cens),
            b"cbc1" => Some(Self::Cbc1),
            b"cbcs" => Some(Self::Cbcs),
            _ => None,
        }
    }

    fn ctr(self) -> bool {
        matches!(self, Self::Cenc | Self::Cens)
    }

    fn patterned(self) -> bool {
        matches!(self, Self::Cens | Self::Cbcs)
    }
}

/// A `seig` sample group entry (CENCSampleEncryptionGroupEntry): the
/// protection of the samples it is assigned to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeigEntry {
    pub protected: bool,
    pub iv_size: u8,
    pub kid: [u8; 16],
    pub constant_iv: Option<Vec<u8>>,
    pub crypt_blocks: u8,
    pub skip_blocks: u8,
}

/// A protected track's `sinf`: the scheme and `tenc` defaults, and the
/// `seig` entries of its sample table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Protection {
    pub scheme: Scheme,
    pub default: SeigEntry,
    pub groups: Vec<SeigEntry>,
}

/// How one sample is encrypted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleEnc {
    pub scheme: Scheme,
    pub kid: [u8; 16],
    /// The initialization vector, 8 or 16 bytes.
    pub iv: Vec<u8>,
    /// `(clear bytes, protected bytes)` runs; empty means the whole sample.
    pub subsamples: Vec<(u16, u32)>,
    pub crypt_blocks: u8,
    pub skip_blocks: u8,
}

impl SampleEnc {
    /// Every subsample is clear: nothing of the sample is encrypted (a protected track may carry
    /// clear samples), so no key is needed.
    pub fn is_clear(&self) -> bool {
        !self.subsamples.is_empty() && self.subsamples.iter().all(|&(_, protected)| protected == 0)
    }
}

fn full_iv(iv: &[u8]) -> Option<[u8; 16]> {
    if iv.len() != 8 && iv.len() != 16 {
        return None;
    }
    let mut out = [0u8; 16];
    out[..iv.len()].copy_from_slice(iv);
    Some(out)
}

/// The counter block incremented by one: an 8-byte IV leaves the low 64 bits
/// as the counter (ISO/IEC 23001-7 9.2), a 16-byte IV counts over all 128.
#[inline(always)]
fn increment(counter: &mut [u8; 16], iv_len: usize) {
    if iv_len == 8 {
        let low = u64::from_be_bytes([
            counter[8], counter[9], counter[10], counter[11],
            counter[12], counter[13], counter[14], counter[15],
        ])
        .wrapping_add(1);
        counter[8..16].copy_from_slice(&low.to_be_bytes());
    } else {
        let full = u128::from_be_bytes(*counter).wrapping_add(1);
        *counter = full.to_be_bytes();
    }
}

struct Ctr<'a, C: BlockCipher + ?Sized> {
    cipher: &'a C,
    counter: [u8; 16],
    iv_len: usize,
    stream: [u8; 16],
    used: usize,
}

impl<C: BlockCipher + ?Sized> Ctr<'_, C> {
    #[inline]
    fn fill_counters(&mut self, dst: &mut [[u8; 16]]) {
        if self.iv_len == 8 {
            let prefix: [u8; 8] = self.counter[..8].try_into().unwrap();
            let mut low = u64::from_be_bytes(self.counter[8..16].try_into().unwrap());
            for slot in dst.iter_mut() {
                slot[..8].copy_from_slice(&prefix);
                slot[8..16].copy_from_slice(&low.to_be_bytes());
                low = low.wrapping_add(1);
            }
            self.counter[8..16].copy_from_slice(&low.to_be_bytes());
        } else {
            let mut full = u128::from_be_bytes(self.counter);
            for slot in dst.iter_mut() {
                *slot = full.to_be_bytes();
                full = full.wrapping_add(1);
            }
            self.counter = full.to_be_bytes();
        }
    }

    fn apply(&mut self, mut data: &mut [u8]) {
        if self.used < 16 {
            let n = (16 - self.used).min(data.len());
            for (b, s) in data[..n].iter_mut().zip(&self.stream[self.used..self.used + n]) {
                *b ^= *s;
            }
            self.used += n;
            data = &mut data[n..];
        }
        if data.is_empty() {
            return;
        }
        // Process 8-block (128-byte) batches to keep hardware/bitsliced AES pipelines full.
        let mut batches = data.chunks_exact_mut(128);
        let mut ks = [[0u8; 16]; 8];
        for batch in &mut batches {
            self.fill_counters(&mut ks);
            self.cipher.encrypt_blocks(&mut ks);
            for (dst, s) in batch.chunks_exact_mut(16).zip(&ks) {
                let c = u128::from_ne_bytes(dst.try_into().unwrap());
                let k = u128::from_ne_bytes(*s);
                dst.copy_from_slice(&(c ^ k).to_ne_bytes());
            }
        }
        let rem = batches.into_remainder();
        let rem_blocks = rem.len() / 16;
        if rem_blocks > 0 {
            let ks_slice = &mut ks[..rem_blocks];
            self.fill_counters(ks_slice);
            self.cipher.encrypt_blocks(ks_slice);
            for (dst, s) in rem[..rem_blocks * 16].chunks_exact_mut(16).zip(ks_slice.iter()) {
                let c = u128::from_ne_bytes(dst.try_into().unwrap());
                let k = u128::from_ne_bytes(*s);
                dst.copy_from_slice(&(c ^ k).to_ne_bytes());
            }
        }
        let tail = &mut rem[rem_blocks * 16..];
        if !tail.is_empty() {
            let tail_len = tail.len();
            self.stream = self.counter;
            self.cipher.encrypt_block(&mut self.stream);
            increment(&mut self.counter, self.iv_len);
            for (b, s) in tail.iter_mut().zip(&self.stream[..tail_len]) {
                *b ^= *s;
            }
            self.used = tail_len;
        }
    }

    /// The next whole keystream block starts a fresh 16-byte unit: the
    /// pattern schemes encrypt only complete blocks.
    fn align(&mut self) {
        self.used = 16;
    }
}

fn cbc_decrypt<C: BlockCipher + ?Sized>(cipher: &C, chain: &mut [u8; 16], data: &mut [u8]) {
    // CBC decryption is parallelizable across ciphertext blocks: decrypt 8 blocks at once, then XOR with prior CT.
    let mut batches = data.chunks_exact_mut(128);
    let mut ct = [[0u8; 16]; 8];
    let mut pt = [[0u8; 16]; 8];
    for batch in &mut batches {
        for (i, src) in batch.chunks_exact(16).enumerate() {
            let b: [u8; 16] = src.try_into().unwrap();
            ct[i] = b;
            pt[i] = b;
        }
        cipher.decrypt_blocks(&mut pt);
        let mut prev = *chain;
        for (i, dst) in batch.chunks_exact_mut(16).enumerate() {
            let x = u128::from_ne_bytes(pt[i]) ^ u128::from_ne_bytes(prev);
            dst.copy_from_slice(&x.to_ne_bytes());
            prev = ct[i];
        }
        *chain = prev;
    }
    let rem = batches.into_remainder();
    let rem_blocks = rem.len() / 16;
    if rem_blocks > 0 {
        for (i, src) in rem[..rem_blocks * 16].chunks_exact(16).enumerate() {
            let b: [u8; 16] = src.try_into().unwrap();
            ct[i] = b;
            pt[i] = b;
        }
        cipher.decrypt_blocks(&mut pt[..rem_blocks]);
        let mut prev = *chain;
        for (i, dst) in rem[..rem_blocks * 16].chunks_exact_mut(16).enumerate() {
            let x = u128::from_ne_bytes(pt[i]) ^ u128::from_ne_bytes(prev);
            dst.copy_from_slice(&x.to_ne_bytes());
            prev = ct[i];
        }
        *chain = prev;
    }
}

/// Decrypts the protected `range` of `data` with the pattern of 16-byte
/// blocks `crypt` encrypted then `skip` clear (no pattern: all whole blocks).
fn for_each_encrypted_run(range: &mut [u8], crypt: usize, skip: usize, mut f: impl FnMut(&mut [u8])) {
    if crypt == 0 {
        let whole = range.len() / 16 * 16;
        f(&mut range[..whole]);
        return;
    }
    let mut at = 0;
    while at + 16 <= range.len() {
        let end = (at + crypt * 16).min(range.len() / 16 * 16);
        if end > at {
            f(&mut range[at..end]);
        }
        at = end + skip * 16;
    }
}

/// Decrypts `data` in place according to `enc`, returning `false` when its subsample
/// map does not add up to the sample size or its IV has no valid size.
pub fn decrypt_in_place<C: BlockCipher + ?Sized>(enc: &SampleEnc, cipher: &C, data: &mut [u8]) -> bool {
    let Some(iv) = full_iv(&enc.iv) else { return false };
    if !enc.subsamples.is_empty() {
        let mut at = 0usize;
        for &(clear, protected) in &enc.subsamples {
            let Some(start) = at.checked_add(usize::from(clear)) else { return false };
            let Some(end) = start.checked_add(protected as usize) else { return false };
            if end > data.len() {
                return false;
            }
            at = end;
        }
        if at != data.len() {
            return false;
        }
    }
    let (crypt, skip) = if enc.scheme.patterned() {
        // A pattern of (0, 0) is "no pattern": every whole block.
        if enc.crypt_blocks == 0 && enc.skip_blocks == 0 {
            (0, 0)
        } else {
            (usize::from(enc.crypt_blocks), usize::from(enc.skip_blocks))
        }
    } else {
        (0, 0)
    };
    if enc.scheme.ctr() {
        // The keystream runs through the protected bytes of every subsample.
        let mut ctr = Ctr { cipher, counter: iv, iv_len: enc.iv.len(), stream: [0; 16], used: 16 };
        if enc.subsamples.is_empty() {
            if enc.scheme.patterned() {
                for_each_encrypted_run(data, crypt, skip, |run| {
                    ctr.align();
                    ctr.apply(run);
                });
            } else {
                ctr.apply(data);
            }
        } else {
            let mut at = 0usize;
            for &(clear, protected) in &enc.subsamples {
                let start = at + usize::from(clear);
                let end = start + protected as usize;
                let range = &mut data[start..end];
                if enc.scheme.patterned() {
                    for_each_encrypted_run(range, crypt, skip, |run| {
                        ctr.align();
                        ctr.apply(run);
                    });
                } else {
                    ctr.apply(range);
                }
                at = end;
            }
        }
    } else {
        // cbc1 chains across the protected ranges of the sample; cbcs starts
        // every subsample's protected range from the IV again.
        let mut chain = iv;
        if enc.subsamples.is_empty() {
            for_each_encrypted_run(data, crypt, skip, |run| cbc_decrypt(cipher, &mut chain, run));
        } else {
            let mut at = 0usize;
            for &(clear, protected) in &enc.subsamples {
                if enc.scheme == Scheme::Cbcs {
                    chain = iv;
                }
                let start = at + usize::from(clear);
                let end = start + protected as usize;
                let range = &mut data[start..end];
                for_each_encrypted_run(range, crypt, skip, |run| cbc_decrypt(cipher, &mut chain, run));
                at = end;
            }
        }
    }
    true
}

/// The clear sample for the encrypted `data`, or `None` when its subsample
/// map does not add up to the sample size or its IV has no valid size.
pub fn decrypt<C: BlockCipher + ?Sized>(enc: &SampleEnc, cipher: &C, data: &[u8]) -> Option<Vec<u8>> {
    let mut out = data.to_vec();
    decrypt_in_place(enc, cipher, &mut out).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A permutation that is its own inverse: enough to check the modes.
    struct Xor;
    impl BlockCipher for Xor {
        fn encrypt_block(&self, block: &mut [u8; 16]) {
            for b in block.iter_mut() {
                *b ^= 0x5a;
            }
        }
        fn decrypt_block(&self, block: &mut [u8; 16]) {
            self.encrypt_block(block);
        }
    }

    fn enc(scheme: Scheme, iv: &[u8], subsamples: Vec<(u16, u32)>) -> SampleEnc {
        SampleEnc { scheme, kid: [0; 16], iv: iv.to_vec(), subsamples, crypt_blocks: 0, skip_blocks: 0 }
    }

    #[test]
    fn counter_mode_runs_through_subsamples_and_counts_the_low_half() {
        let iv = [0, 0, 0, 0, 0, 0, 0, 7];
        // Zero ciphertext decrypts to the keystream: block n is (iv || n) ^ 0x5a.
        let data = vec![0u8; 40];
        let out = decrypt(&enc(Scheme::Cenc, &iv, vec![(4, 20), (0, 16)]), &Xor, &data).unwrap();
        assert_eq!(&out[..4], &[0, 0, 0, 0]);
        // First protected byte: counter 0, byte 0 of the stream.
        assert_eq!(out[4], 0x5a ^ 0);
        assert_eq!(out[11], 0x5a ^ 7);
        // The second block of the stream begins at the sixteenth protected byte.
        assert_eq!(out[4 + 15], 0x5a);
        assert_eq!(out[4 + 16 + 7], 0x5a ^ 7 ^ 0 ^ 0);
        let mut again = out.clone();
        // Applying the same stream twice restores the input.
        let twice = decrypt(&enc(Scheme::Cenc, &iv, vec![(4, 20), (0, 16)]), &Xor, &again).unwrap();
        again.fill(0);
        assert_eq!(twice, again);
    }

    #[test]
    fn a_subsample_map_that_misses_the_sample_size_fails() {
        assert!(decrypt(&enc(Scheme::Cenc, &[0; 8], vec![(4, 20)]), &Xor, &[0u8; 30]).is_none());
        assert!(decrypt(&enc(Scheme::Cenc, &[0; 5], vec![]), &Xor, &[0u8; 30]).is_none());
    }

    #[test]
    fn cbcs_pattern_leaves_the_skip_blocks_and_the_partial_tail_clear() {
        let mut e = enc(Scheme::Cbcs, &[1; 16], vec![]);
        e.crypt_blocks = 1;
        e.skip_blocks = 1;
        let data: Vec<u8> = (0..70u8).collect();
        let out = decrypt(&e, &Xor, &data).unwrap();
        // Block 0 is decrypted (chain = IV), block 1 is skipped, block 2 decrypted
        // with the chain still the first block's ciphertext, the 6-byte tail is clear.
        assert_ne!(&out[..16], &data[..16]);
        assert_eq!(&out[16..32], &data[16..32]);
        assert_ne!(&out[32..48], &data[32..48]);
        assert_eq!(&out[48..], &data[48..]);
    }
}
