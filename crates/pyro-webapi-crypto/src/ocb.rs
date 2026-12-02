//! AES-OCB (RFC 7253, OCB3) for Web Crypto's "AES-OCB": nonces of 1 to 15 bytes, tags of 64, 96 or
//! 128 bits, over the AES block function of the parent module.

use super::{operation_error, Aes};
use pyro_js::JsResult;

fn xor16(a: &mut [u8; 16], b: &[u8; 16]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

/// double(S) of RFC 7253: S * x in GF(2^128) with the polynomial x^128 + x^7 + x^2 + x + 1.
fn double(block: &[u8; 16]) -> [u8; 16] {
    let v = u128::from_be_bytes(*block);
    ((v << 1) ^ if v >> 127 == 1 { 0x87 } else { 0 }).to_be_bytes()
}

/// The key-dependent masks L_*, L_$ and L_0, L_1, ... (made as far as a message needs).
struct Masks {
    star: [u8; 16],
    dollar: [u8; 16],
    l: Vec<[u8; 16]>,
}

impl Masks {
    fn new(cipher: &Aes) -> Masks {
        let mut star = [0u8; 16];
        cipher.encrypt(&mut star);
        let dollar = double(&star);
        Masks { star, dollar, l: vec![double(&dollar)] }
    }

    /// L_{ntz(i)} for the 1-based block number `i`.
    fn for_block(&mut self, i: usize) -> [u8; 16] {
        let n = i.trailing_zeros() as usize;
        while self.l.len() <= n {
            let next = double(self.l.last().expect("L_0 exists"));
            self.l.push(next);
        }
        self.l[n]
    }
}

/// HASH(K, A): the authenticated data folded into one block.
fn hash(cipher: &Aes, masks: &mut Masks, aad: &[u8]) -> [u8; 16] {
    let (mut sum, mut offset) = ([0u8; 16], [0u8; 16]);
    let mut blocks = aad.chunks_exact(16);
    for (i, chunk) in blocks.by_ref().enumerate() {
        xor16(&mut offset, &masks.for_block(i + 1));
        let mut b: [u8; 16] = chunk.try_into().expect("16-byte chunk");
        xor16(&mut b, &offset);
        cipher.encrypt(&mut b);
        xor16(&mut sum, &b);
    }
    let rest = blocks.remainder();
    if !rest.is_empty() {
        xor16(&mut offset, &masks.star);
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
pub(super) fn ocb(
    cipher: &Aes,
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

    let mut masks = Masks::new(cipher);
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

    let mut out = Vec::with_capacity(data.len());
    let mut checksum = [0u8; 16];
    let mut blocks = body.chunks_exact(16);
    for (i, chunk) in blocks.by_ref().enumerate() {
        xor16(&mut offset, &masks.for_block(i + 1));
        let mut b: [u8; 16] = chunk.try_into().expect("16-byte chunk");
        let plain_in = b;
        xor16(&mut b, &offset);
        if encrypt {
            cipher.encrypt(&mut b);
        } else {
            cipher.decrypt(&mut b);
        }
        xor16(&mut b, &offset);
        xor16(&mut checksum, if encrypt { &plain_in } else { &b });
        out.extend_from_slice(&b);
    }
    let rest = blocks.remainder();
    if !rest.is_empty() {
        xor16(&mut offset, &masks.star);
        let mut pad = offset;
        cipher.encrypt(&mut pad);
        let start = out.len();
        out.extend(rest.iter().zip(&pad).map(|(r, p)| r ^ p));
        // The checksum takes the plaintext tail, then a 1 bit.
        let plain = if encrypt { rest } else { &out[start..] };
        let mut padded = [0u8; 16];
        padded[..plain.len()].copy_from_slice(plain);
        padded[plain.len()] = 0x80;
        xor16(&mut checksum, &padded);
    }
    xor16(&mut checksum, &offset);
    xor16(&mut checksum, &masks.dollar);
    cipher.encrypt(&mut checksum);
    xor16(&mut checksum, &hash(cipher, &mut masks, aad));
    let tag = &checksum[..tag_bytes];
    if encrypt {
        out.extend_from_slice(tag);
    } else if tag.iter().zip(given).fold(0u8, |diff, (a, b)| diff | (a ^ b)) != 0 {
        return Err(operation_error("The AES-OCB authentication tag does not match"));
    }
    Ok(out)
}
