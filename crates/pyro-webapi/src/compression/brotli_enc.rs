//! A small Brotli (RFC 7932) compressor for `CompressionStream("brotli")`.
//!
//! The Compression Standard asks only for a valid brotli stream, so this is a
//! greedy LZ77 matcher with one hash slot per 4-byte prefix and one set of
//! canonical prefix codes per meta-block (one literal, one command and one
//! distance code, no block switching or context modelling). It never uses the
//! static dictionary, the distance cache or implicit distances, so the 122 KB
//! dictionary stays in the decoder only. A meta-block that would not shrink is
//! stored uncompressed. Input is buffered into 128 KiB meta-blocks, the last
//! meta-block is an empty one (ISLAST + ISLASTEMPTY) written by `finish`.

const WBITS: u32 = 20;
/// The farthest back a copy may reach: the window size, (1 << WBITS) - 16.
const MAX_DISTANCE: usize = (1 << WBITS) - 16;
const BLOCK: usize = 1 << 17;
const HASH_BITS: u32 = 15;

/// (base, extra bits) of the 24 insert length codes (RFC 7932 section 5).
const INSERT: [(u32, u32); 24] = [
    (0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 1), (8, 1), (10, 2), (14, 2), (18, 3), (26, 3),
    (34, 4), (50, 4), (66, 5), (98, 5), (130, 6), (194, 7), (322, 8), (578, 9), (1090, 10), (2114, 12),
    (6210, 14), (22594, 24),
];
/// (base, extra bits) of the 24 copy length codes.
const COPY: [(u32, u32); 24] = [
    (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 1), (12, 1), (14, 2), (18, 2),
    (22, 3), (30, 3), (38, 4), (54, 4), (70, 5), (102, 5), (134, 6), (198, 7), (326, 8), (582, 9),
    (1094, 10), (2118, 24),
];
/// Which block of 64 insert-and-copy symbols holds (insert code / 8, copy code / 8), using the
/// variants that read an explicit distance: 128, 192, 384 / 256, 320, 512 / 448, 576, 640.
const CELL: [[usize; 3]; 3] = [[2, 3, 6], [4, 5, 8], [7, 9, 10]];
/// The order the 18 code length code lengths are sent in.
const CL_ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
/// The fixed code of a code length code length 0..=5: (bits, bit count).
const CL_CODE: [(u32, u32); 6] = [(0, 2), (7, 4), (3, 3), (2, 2), (1, 2), (15, 4)];

/// LSB-first bit packing.
struct Bits {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, value: u32, nbits: u32) {
        self.acc |= (value as u64) << self.n;
        self.n += nbits;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
}

/// Code lengths (at most `limit`) of a complete prefix code for the symbols with a count; needs
/// two or more of them. Counts are raised to a floor that doubles until the tree is shallow enough.
fn code_lengths(counts: &[u32], limit: u32) -> Vec<u8> {
    let used: Vec<usize> = (0..counts.len()).filter(|&i| counts[i] > 0).collect();
    let n = used.len();
    let mut lens = vec![0u8; counts.len()];
    let mut floor = 1u32;
    loop {
        let mut leaves: Vec<(u64, usize)> = used.iter().map(|&s| (counts[s].max(floor) as u64, s)).collect();
        leaves.sort_unstable();
        let mut weight: Vec<u64> = leaves.iter().map(|l| l.0).collect();
        let mut parent = vec![0usize; 2 * n - 1];
        // Leaves are consumed in order, internal nodes in the order they were made.
        let (mut a, mut b) = (0usize, n);
        while weight.len() < 2 * n - 1 {
            let mut pair = [0usize; 2];
            for slot in pair.iter_mut() {
                if a < n && (b >= weight.len() || weight[a] <= weight[b]) {
                    *slot = a;
                    a += 1;
                } else {
                    *slot = b;
                    b += 1;
                }
            }
            let at = weight.len();
            parent[pair[0]] = at;
            parent[pair[1]] = at;
            let sum = weight[pair[0]] + weight[pair[1]];
            weight.push(sum);
        }
        let mut depth = vec![0u32; 2 * n - 1];
        for i in (0..2 * n - 2).rev() {
            depth[i] = depth[parent[i]] + 1;
        }
        if depth[..n].iter().all(|&d| d <= limit) {
            for (k, leaf) in leaves.iter().enumerate() {
                lens[leaf.1] = depth[k] as u8;
            }
            return lens;
        }
        floor *= 2;
    }
}

/// Canonical codes for `lens` (RFC 7932 section 3.2), bit-reversed so they are written LSB first.
fn canonical(lens: &[u8]) -> Vec<u16> {
    let mut count = [0u32; 17];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 17];
    let mut code = 0;
    for l in 1..16 {
        code = (code + count[l - 1]) << 1;
        next[l] = code;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            (c.reverse_bits() >> (32 - l as u32)) as u16
        })
        .collect()
}

/// One prefix code: a "simple" one for at most two symbols, a complex one otherwise.
struct Prefix {
    /// The symbols of a simple code (empty for a complex one).
    simple: Vec<usize>,
    lens: Vec<u8>,
    codes: Vec<u16>,
    /// Bits of a symbol in a simple code: ceil(log2(alphabet size)).
    symbol_bits: u32,
}

impl Prefix {
    fn new(counts: &[u32], symbol_bits: u32) -> Prefix {
        let mut used: Vec<usize> = (0..counts.len()).filter(|&i| counts[i] > 0).collect();
        if used.is_empty() {
            used.push(0);
        }
        if used.len() > 2 {
            let lens = code_lengths(counts, 15);
            let codes = canonical(&lens);
            return Prefix { simple: Vec::new(), lens, codes, symbol_bits };
        }
        // One symbol takes no bits; two take one bit each, the smaller one is 0.
        let mut lens = vec![0u8; counts.len()];
        let mut codes = vec![0u16; counts.len()];
        if used.len() == 2 {
            lens[used[0]] = 1;
            lens[used[1]] = 1;
            codes[used[1]] = 1;
        }
        Prefix { simple: used, lens, codes, symbol_bits }
    }

    fn write_header(&self, w: &mut Bits) {
        if !self.simple.is_empty() {
            // HSKIP 1 marks a simple code, then NSYM - 1 and the symbols.
            w.put(1, 2);
            w.put(self.simple.len() as u32 - 1, 2);
            for &s in &self.simple {
                w.put(s as u32, self.symbol_bits);
            }
            return;
        }
        // Code lengths up to the last used symbol (the decoder stops when the code is complete) as
        // code length symbols: 0..=15 literally, 17 repeats a zero 3..=10 times, chained for more.
        let last = self.lens.iter().rposition(|&l| l != 0).expect("a complex code has symbols");
        let mut tokens: Vec<(u8, u8)> = Vec::new();
        let mut i = 0;
        while i <= last {
            if self.lens[i] != 0 {
                tokens.push((self.lens[i], 0));
                i += 1;
                continue;
            }
            let mut j = i;
            while j <= last && self.lens[j] == 0 {
                j += 1;
            }
            let run = j - i;
            i = j;
            if run < 3 {
                tokens.extend(std::iter::repeat((0, 0)).take(run));
                continue;
            }
            // A repeat code that follows itself continues the count: (count - 2) * 8 + extra + 3.
            let start = tokens.len();
            let mut r = run - 3;
            loop {
                tokens.push((17, (r & 7) as u8));
                r >>= 3;
                if r == 0 {
                    break;
                }
                r -= 1;
            }
            tokens[start..].reverse();
        }
        let mut histogram = [0u32; 18];
        for &(symbol, _) in &tokens {
            histogram[symbol as usize] += 1;
        }
        // A single code length symbol would need a one-symbol code: give it a partner instead.
        if histogram.iter().filter(|&&c| c > 0).count() == 1 {
            histogram[if tokens[0].0 == 0 { 1 } else { 0 }] += 1;
        }
        let cl_lens = code_lengths(&histogram, 5);
        let cl_codes = canonical(&cl_lens);
        w.put(0, 2); // HSKIP 0
        let sent = CL_ORDER.iter().rposition(|&s| cl_lens[s] != 0).expect("code length codes") + 1;
        let mut space = 0;
        for &s in &CL_ORDER[..sent] {
            let (bits, count) = CL_CODE[cl_lens[s] as usize];
            w.put(bits, count);
            if cl_lens[s] != 0 {
                space += 32 >> cl_lens[s];
                if space == 32 {
                    break;
                }
            }
        }
        for &(symbol, extra) in &tokens {
            w.put(cl_codes[symbol as usize] as u32, cl_lens[symbol as usize] as u32);
            if symbol == 17 {
                w.put(extra as u32, 3);
            }
        }
    }

    fn put(&self, w: &mut Bits, symbol: usize) {
        if self.lens[symbol] != 0 {
            w.put(self.codes[symbol] as u32, self.lens[symbol] as u32);
        }
    }
}

fn length_code(table: &[(u32, u32); 24], value: u32) -> usize {
    table.iter().rposition(|&(base, _)| base <= value).unwrap_or(0)
}

/// Distance symbol, extra bit count and extra bits for a backward distance (NPOSTFIX = NDIRECT = 0,
/// RFC 7932 section 4): distance + 3 = ((2 + low bit) << nbits) + extra.
fn distance_code(distance: u32) -> (usize, u32, u32) {
    let v = distance + 3;
    let nbits = 31 - v.leading_zeros() - 1;
    (16 + 2 * (nbits as usize - 1) + ((v >> nbits) & 1) as usize, nbits, v & ((1 << nbits) - 1))
}

fn hash(bytes: &[u8]) -> usize {
    let v = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    (v.wrapping_mul(0x1e35a7bd) >> (32 - HASH_BITS)) as usize
}

pub(super) struct BrotliEncoder {
    bits: Bits,
    /// Up to a window of already encoded bytes, then the bytes of the meta-block being filled.
    window: Vec<u8>,
    block_start: usize,
    /// The last position in `window` seen for each hash; a stale slot is harmless as every match
    /// is checked against the bytes.
    table: Vec<u32>,
}

impl BrotliEncoder {
    pub(super) fn new() -> BrotliEncoder {
        let mut bits = Bits { out: Vec::new(), acc: 0, n: 0 };
        // WBITS: a 1 then three bits for 18..=24.
        bits.put(1, 1);
        bits.put(WBITS - 17, 3);
        BrotliEncoder { bits, window: Vec::new(), block_start: 0, table: vec![0; 1 << HASH_BITS] }
    }

    /// Takes the whole bytes written so far.
    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bits.out)
    }

    pub(super) fn push(&mut self, mut input: &[u8]) -> Vec<u8> {
        while !input.is_empty() {
            let take = (BLOCK - (self.window.len() - self.block_start)).min(input.len());
            self.window.extend_from_slice(&input[..take]);
            input = &input[take..];
            if self.window.len() - self.block_start == BLOCK {
                self.encode_block();
            }
        }
        self.take()
    }

    pub(super) fn finish(&mut self) -> Vec<u8> {
        if self.window.len() > self.block_start {
            self.encode_block();
        }
        // The last meta-block: ISLAST and ISLASTEMPTY.
        self.bits.put(3, 2);
        self.bits.align();
        self.take()
    }

    fn meta_block_header(&mut self, length: usize) {
        let nibbles = if length - 1 < 1 << 16 {
            4
        } else if length - 1 < 1 << 20 {
            5
        } else {
            6
        };
        self.bits.put(0, 1); // ISLAST
        self.bits.put(nibbles - 4, 2); // MNIBBLES
        self.bits.put((length - 1) as u32, 4 * nibbles);
    }

    fn encode_block(&mut self) {
        let start = self.block_start;
        let end = self.window.len();
        let length = end - start;
        let w = &self.window[..];
        // Commands: (literals to insert, bytes to copy, distance); the last may have no copy.
        let mut commands: Vec<(u32, u32, u32)> = Vec::new();
        let (mut i, mut literal_start) = (start, start);
        while i + 4 <= end {
            let h = hash(&w[i..]);
            let candidate = self.table[h] as usize;
            self.table[h] = i as u32;
            if candidate < i && i - candidate <= MAX_DISTANCE && w[candidate..candidate + 4] == w[i..i + 4] {
                let mut copy = 4;
                while i + copy < end && w[candidate + copy] == w[i + copy] {
                    copy += 1;
                }
                commands.push(((i - literal_start) as u32, copy as u32, (i - candidate) as u32));
                for j in i + 1..(i + copy).min(end - 3) {
                    self.table[hash(&w[j..])] = j as u32;
                }
                i += copy;
                literal_start = i;
            } else {
                i += 1;
            }
        }
        if literal_start < end {
            commands.push(((end - literal_start) as u32, 0, 0));
        }

        // Histograms of the three alphabets: 256 literals, 704 insert-and-copy commands, 64 distances.
        let mut literals = [0u32; 256];
        let mut command_counts = [0u32; 704];
        let mut distances = [0u32; 64];
        let mut planned = Vec::with_capacity(commands.len());
        let mut at = start;
        for &(insert, copy, distance) in &commands {
            for &b in &w[at..at + insert as usize] {
                literals[b as usize] += 1;
            }
            at += (insert + copy) as usize;
            // The copy length of a final insert-only command is never read; any code will do.
            let insert_code = length_code(&INSERT, insert);
            let copy_code = length_code(&COPY, copy.max(2));
            let symbol = CELL[insert_code >> 3][copy_code >> 3] * 64 + ((insert_code & 7) << 3) + (copy_code & 7);
            command_counts[symbol] += 1;
            let distance = (copy != 0).then(|| distance_code(distance));
            if let Some((code, _, _)) = distance {
                distances[code] += 1;
            }
            planned.push((symbol, insert_code, copy_code, distance));
        }
        let literal_code = Prefix::new(&literals, 8);
        let command_code = Prefix::new(&command_counts, 10);
        let distance_prefix = Prefix::new(&distances, 6);

        let mark = (self.bits.out.len(), self.bits.acc, self.bits.n);
        self.meta_block_header(length);
        let w = &self.window[..];
        let bits = &mut self.bits;
        bits.put(0, 1); // ISUNCOMPRESSED
        bits.put(0, 3); // one block type each for literals, commands and distances
        bits.put(0, 6); // NPOSTFIX 0, NDIRECT 0
        bits.put(0, 2); // the one literal block type's context mode
        bits.put(0, 2); // one literal tree, one distance tree: no context maps
        literal_code.write_header(bits);
        command_code.write_header(bits);
        distance_prefix.write_header(bits);
        let mut at = start;
        for (&(insert, copy, _), &(symbol, insert_code, copy_code, distance)) in commands.iter().zip(&planned) {
            command_code.put(bits, symbol);
            bits.put(insert - INSERT[insert_code].0, INSERT[insert_code].1);
            bits.put(copy.max(2) - COPY[copy_code].0, COPY[copy_code].1);
            for &b in &w[at..at + insert as usize] {
                literal_code.put(bits, b as usize);
            }
            at += (insert + copy) as usize;
            if let Some((code, nbits, extra)) = distance {
                distance_prefix.put(bits, code);
                bits.put(extra, nbits);
            }
        }
        // Store the block instead when coding it did not make it smaller than a stored one.
        if self.bits.out.len() - mark.0 > length + 4 {
            self.bits.out.truncate(mark.0);
            self.bits.acc = mark.1;
            self.bits.n = mark.2;
            self.meta_block_header(length);
            self.bits.put(1, 1); // ISUNCOMPRESSED
            self.bits.align();
            self.bits.out.extend_from_slice(&self.window[start..end]);
        }

        // Keep one window of history for the next block's matches.
        self.block_start = end;
        if end > MAX_DISTANCE {
            let drop = end - MAX_DISTANCE;
            self.window.drain(..drop);
            self.block_start -= drop;
            for slot in self.table.iter_mut() {
                *slot = slot.saturating_sub(drop as u32);
            }
        }
    }
}
