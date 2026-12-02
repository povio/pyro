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
/// Rotation offsets of the rho step in the order the pi permutation visits the lanes.
const RHO: [u32; 24] = [1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44];
const PI: [usize; 24] = [10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1];

/// Keccak-p[1600, rounds]: the last `rounds` of Keccak-f's 24 rounds.
fn keccak_p(a: &mut [u64; 25], rounds: usize) {
    for &rc in &RC[24 - rounds..] {
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        let mut carried = a[1];
        for i in 0..24 {
            let lane = a[PI[i]];
            a[PI[i]] = carried.rotate_left(RHO[i]);
            carried = lane;
        }
        for y in 0..5 {
            let row = [a[5 * y], a[5 * y + 1], a[5 * y + 2], a[5 * y + 3], a[5 * y + 4]];
            for x in 0..5 {
                a[5 * y + x] = row[x] ^ (!row[(x + 1) % 5] & row[(x + 2) % 5]);
            }
        }
        a[0] ^= rc;
    }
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
        while !data.is_empty() {
            if self.pos % 8 == 0 && data.len() >= 8 {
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

    pub(super) fn squeeze(&mut self, out: &mut [u8]) {
        for byte in out {
            if self.pos == self.rate {
                keccak_p(&mut self.a, self.rounds);
                self.pos = 0;
            }
            *byte = (self.a[self.pos / 8] >> (8 * (self.pos % 8))) as u8;
            self.pos += 1;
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
fn left_encode(x: usize) -> Vec<u8> {
    let b = x.to_be_bytes();
    let skip = b.iter().position(|&v| v != 0).unwrap_or(7);
    let mut out = vec![(8 - skip) as u8];
    out.extend_from_slice(&b[skip..]);
    out
}

/// right_encode(x): x big-endian, then the byte count.
fn right_encode(x: usize) -> Vec<u8> {
    let mut out = left_encode(x);
    let count = out.remove(0);
    out.push(count);
    out
}

fn encode_string(s: &[u8]) -> Vec<u8> {
    let mut out = left_encode(s.len() * 8);
    out.extend_from_slice(s);
    out
}

/// bytepad(parts, rate): left_encode(rate), the parts, zeros up to a multiple of `rate`.
fn bytepad(parts: &[&[u8]], rate: usize) -> Vec<u8> {
    let mut out = left_encode(rate);
    for part in parts {
        out.extend_from_slice(part);
    }
    out.resize(out.len().div_ceil(rate) * rate, 0);
    out
}

/// cSHAKE with `bits` (128 or 256) of security; with no function name and no customization it is
/// SHAKE (domain 0x1F), otherwise the name and customization are absorbed first (domain 0x04).
fn cshake(bits: usize, function_name: &[u8], customization: &[u8]) -> (Sponge, u8) {
    let mut sponge = Sponge::new(200 - bits / 4, 24);
    if function_name.is_empty() && customization.is_empty() {
        return (sponge, 0x1f);
    }
    sponge.absorb(&bytepad(&[&encode_string(function_name), &encode_string(customization)], sponge.rate));
    (sponge, 0x04)
}

fn turboshake(bits: usize, data: &[u8], domain: u8, length: usize) -> Vec<u8> {
    let mut sponge = Sponge::new(200 - bits / 4, 12);
    sponge.absorb(data);
    sponge.output(domain, length)
}

/// RFC 9861 length_encode(x): x big-endian without leading zeros, then the byte count (0 for 0).
fn length_encode(x: usize) -> Vec<u8> {
    let b = x.to_be_bytes();
    let skip = b.iter().position(|&v| v != 0).unwrap_or(8);
    let mut out = b[skip..].to_vec();
    out.push((8 - skip) as u8);
    out
}

/// KT128 / KT256 (`bits` 128 or 256): TurboSHAKE over M || C || length_encode(|C|), in one node up
/// to 8192 bytes, else a final node over the first chunk and the chaining values of the others.
fn kangaroo_twelve(bits: usize, message: &[u8], customization: &[u8], length: usize) -> Vec<u8> {
    const CHUNK: usize = 8192;
    let mut s = Vec::with_capacity(message.len() + customization.len() + 9);
    s.extend_from_slice(message);
    s.extend_from_slice(customization);
    s.extend_from_slice(&length_encode(customization.len()));
    if s.len() <= CHUNK {
        return turboshake(bits, &s, 0x07, length);
    }
    let mut node = Sponge::new(200 - bits / 4, 12);
    node.absorb(&s[..CHUNK]);
    node.absorb(&[3, 0, 0, 0, 0, 0, 0, 0]);
    let leaves = s[CHUNK..].chunks(CHUNK);
    let count = leaves.len();
    for leaf in leaves {
        node.absorb(&turboshake(bits, leaf, 0x0b, bits / 4));
    }
    node.absorb(&length_encode(count));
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
            sponge.absorb(&bytepad(&[&encode_string(first)], sponge.rate));
            sponge.absorb(data);
            sponge.absorb(&right_encode(length * 8));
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
