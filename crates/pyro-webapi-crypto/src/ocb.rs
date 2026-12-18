//! AES-OCB (RFC 7253, OCB3) for Web Crypto's "AES-OCB": nonces of 1 to 15 bytes, tags of 64, 96 or
//! 128 bits, over the AES block function of the parent module.

use super::{operation_error, Aes};
use pyro_js::JsResult;

#[inline]
fn xor16(a: &mut [u8; 16], b: &[u8; 16]) {
    let x = u128::from_ne_bytes(*a) ^ u128::from_ne_bytes(*b);
    *a = x.to_ne_bytes();
}

/// double(S) of RFC 7253: S * x in GF(2^128) with the polynomial x^128 + x^7 + x^2 + x + 1.
#[inline]
fn double(block: &[u8; 16]) -> [u8; 16] {
    let v = u128::from_be_bytes(*block);
    ((v << 1) ^ if v >> 127 == 1 { 0x87 } else { 0 }).to_be_bytes()
}

/// Precomputed key-dependent OCB masks: `L_*`, `L_$` and `L_0 .. L_31` (covers up to 2^32 blocks = 64 GiB).
pub(super) struct CachedOcbKey {
    cipher: Aes,
    star: [u8; 16],
    dollar: [u8; 16],
    l: [[u8; 16]; 32],
}

impl CachedOcbKey {
    pub(super) fn new(key: &[u8]) -> JsResult<Self> {
        let cipher = Aes::new(key)?;
        let mut star = [0u8; 16];
        cipher.encrypt(&mut star);
        let dollar = double(&star);
        let mut l = [[0u8; 16]; 32];
        l[0] = double(&dollar);
        for i in 1..32 {
            l[i] = double(&l[i - 1]);
        }
        Ok(Self { cipher, star, dollar, l })
    }
}

/// HASH(K, A): the authenticated data folded into one block.
fn hash(key: &CachedOcbKey, aad: &[u8]) -> [u8; 16] {
    let cipher = &key.cipher;
    let (mut sum, mut offset) = ([0u8; 16], [0u8; 16]);
    let mut blocks = aad.chunks_exact(16);
    let mut buf = [aes::Block::default(); 8];
    let mut idx = 0usize;
    while blocks.len() >= 8 {
        for b in &mut buf {
            idx += 1;
            xor16(&mut offset, &key.l[idx.trailing_zeros() as usize]);
            let chunk: &[u8; 16] = blocks.next().expect("8 blocks").try_into().expect("16-byte chunk");
            let mut blk = *chunk;
            xor16(&mut blk, &offset);
            b.copy_from_slice(&blk);
        }
        cipher.encrypt_blocks(&mut buf);
        for b in &buf {
            xor16(&mut sum, b.as_ref());
        }
    }
    let rem_blocks = blocks.len();
    if rem_blocks > 0 {
        for b in &mut buf[..rem_blocks] {
            idx += 1;
            xor16(&mut offset, &key.l[idx.trailing_zeros() as usize]);
            let chunk: &[u8; 16] = blocks.next().expect("rem block").try_into().expect("16-byte chunk");
            let mut blk = *chunk;
            xor16(&mut blk, &offset);
            b.copy_from_slice(&blk);
        }
        cipher.encrypt_blocks(&mut buf[..rem_blocks]);
        for b in &buf[..rem_blocks] {
            xor16(&mut sum, b.as_ref());
        }
    }
    let rest = blocks.remainder();
    if !rest.is_empty() {
        xor16(&mut offset, &key.star);
        let mut b = [0u8; 16];
        b[..rest.len()].copy_from_slice(rest);
        b[rest.len()] = 0x80;
        xor16(&mut b, &offset);
        cipher.encrypt(&mut b);
        xor16(&mut sum, &b);
    }
    sum
}

/// Encrypts `data` (the result is ciphertext || tag) or decrypts `data` (ciphertext || tag) and
/// checks the tag, all in OperationErrors for bad parameters or a bad tag.
pub(super) fn ocb_cached(
    key: &CachedOcbKey,
    encrypt: bool,
    nonce: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_bytes: usize,
) -> JsResult<Vec<u8>> {
    if nonce.is_empty() || nonce.len() > 15 {
        return Err(operation_error("The AES-OCB iv must be 1 to 15 bytes"));
    }
    if !matches!(tag_bytes, 8 | 12 | 16) {
        return Err(operation_error("The AES-OCB tag length must be 64, 96 or 128 bits"));
    }
    let (body, given) = if encrypt {
        (data, &[][..])
    } else if data.len() < tag_bytes {
        return Err(operation_error("The AES-OCB ciphertext is shorter than its tag"));
    } else {
        data.split_at(data.len() - tag_bytes)
    };

    let cipher = &key.cipher;
    // Nonce block: TAGLEN mod 128 in 7 bits, zeros, a 1, then the nonce. Its last 6 bits pick the
    // window of Stretch (Ktop and 64 more bits of it) that is Offset_0.
    let mut block = [0u8; 16];
    block[16 - nonce.len()..].copy_from_slice(nonce);
    block[15 - nonce.len()] |= 1;
    block[0] |= (((tag_bytes * 8) % 128) as u8) << 1;
    let bottom = (block[15] & 0x3f) as usize;
    block[15] &= 0xc0;
    cipher.encrypt(&mut block);
    let mut stretch = [0u8; 24];
    stretch[..16].copy_from_slice(&block);
    for i in 0..8 {
        stretch[16 + i] = block[i] ^ block[i + 1];
    }
    let (byte, bit) = (bottom / 8, bottom % 8);
    let mut offset = [0u8; 16];
    for (i, o) in offset.iter_mut().enumerate() {
        *o = if bit == 0 { stretch[byte + i] } else { (stretch[byte + i] << bit) | (stretch[byte + i + 1] >> (8 - bit)) };
    }

    let full_len = body.len() & !15;
    let rest = &body[full_len..];
    let out_len = if encrypt { body.len() + tag_bytes } else { body.len() };
    let mut out = vec![0u8; out_len];
    let mut checksum = [0u8; 16];

    #[cfg(target_arch = "aarch64")]
    if let Aes::Armv8(hw) = cipher {
        let (new_off, new_chk) =
            unsafe { hw.ocb_crypt_blocks(encrypt, &key.l, offset, &body[..full_len], &mut out[..full_len]) };
        offset = new_off;
        checksum = new_chk;
    } else {
        ocb_crypt_generic(key, encrypt, &mut offset, &mut checksum, &body[..full_len], &mut out[..full_len]);
    }
    #[cfg(not(target_arch = "aarch64"))]
    ocb_crypt_generic(key, encrypt, &mut offset, &mut checksum, &body[..full_len], &mut out[..full_len]);

    if !rest.is_empty() {
        xor16(&mut offset, &key.star);
        let mut pad = offset;
        cipher.encrypt(&mut pad);
        for (dst, (&r, &p)) in out[full_len..body.len()].iter_mut().zip(rest.iter().zip(&pad)) {
            *dst = r ^ p;
        }
        // The checksum takes the plaintext tail, then a 1 bit.
        let plain = if encrypt { rest } else { &out[full_len..body.len()] };
        let mut padded = [0u8; 16];
        padded[..plain.len()].copy_from_slice(plain);
        padded[plain.len()] = 0x80;
        xor16(&mut checksum, &padded);
    }
    xor16(&mut checksum, &offset);
    xor16(&mut checksum, &key.dollar);
    cipher.encrypt(&mut checksum);
    if !aad.is_empty() {
        xor16(&mut checksum, &hash(key, aad));
    }
    let tag = &checksum[..tag_bytes];
    if encrypt {
        out[body.len()..].copy_from_slice(tag);
    } else if tag.iter().zip(given).fold(0u8, |diff, (a, b)| diff | (a ^ b)) != 0 {
        return Err(operation_error("The AES-OCB authentication tag does not match"));
    }
    Ok(out)
}

fn ocb_crypt_generic(
    key: &CachedOcbKey,
    encrypt: bool,
    offset: &mut [u8; 16],
    checksum: &mut [u8; 16],
    src: &[u8],
    dst: &mut [u8],
) {
    let cipher = &key.cipher;
    let mut blocks = src.chunks_exact(16);
    let mut dst_blocks = dst.chunks_exact_mut(16);
    let mut buf = [aes::Block::default(); 8];
    let mut offsets = [[0u8; 16]; 8];
    let mut idx = 0usize;
    while blocks.len() >= 8 {
        for i in 0..8 {
            idx += 1;
            xor16(offset, &key.l[idx.trailing_zeros() as usize]);
            offsets[i] = *offset;
            let chunk: &[u8; 16] = blocks.next().expect("8 blocks").try_into().expect("16-byte chunk");
            let mut blk = *chunk;
            if encrypt {
                xor16(checksum, &blk);
            }
            xor16(&mut blk, offset);
            buf[i].copy_from_slice(&blk);
        }
        if encrypt {
            cipher.encrypt_blocks(&mut buf);
        } else {
            cipher.decrypt_blocks(&mut buf);
        }
        for i in 0..8 {
            let mut b: [u8; 16] = buf[i].into();
            xor16(&mut b, &offsets[i]);
            if !encrypt {
                xor16(checksum, &b);
            }
            dst_blocks.next().expect("8 dst").copy_from_slice(&b);
        }
    }
    let rem_blocks = blocks.len();
    if rem_blocks > 0 {
        for i in 0..rem_blocks {
            idx += 1;
            xor16(offset, &key.l[idx.trailing_zeros() as usize]);
            offsets[i] = *offset;
            let chunk: &[u8; 16] = blocks.next().expect("rem block").try_into().expect("16-byte chunk");
            let mut blk = *chunk;
            if encrypt {
                xor16(checksum, &blk);
            }
            xor16(&mut blk, offset);
            buf[i].copy_from_slice(&blk);
        }
        if encrypt {
            cipher.encrypt_blocks(&mut buf[..rem_blocks]);
        } else {
            cipher.decrypt_blocks(&mut buf[..rem_blocks]);
        }
        for i in 0..rem_blocks {
            let mut b: [u8; 16] = buf[i].into();
            xor16(&mut b, &offsets[i]);
            if !encrypt {
                xor16(checksum, &b);
            }
            dst_blocks.next().expect("rem dst").copy_from_slice(&b);
        }
    }
}
