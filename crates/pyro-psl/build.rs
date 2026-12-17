use std::collections::{BTreeMap, HashMap, VecDeque};
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

#[derive(Default)]
struct TrieNode {
    is_suffix: bool,
    has_wildcard: bool,
    is_exception: bool,
    children: BTreeMap<Vec<u8>, TrieNode>,
}

const D2_TABLE_BITS: u32 = 14;
const D2_TABLE_SIZE: usize = 1 << D2_TABLE_BITS; // 16384 (256 KB)
const D2_TABLE_MASK: usize = D2_TABLE_SIZE - 1;

const D3_TABLE_BITS: u32 = 13;
const D3_TABLE_SIZE: usize = 1 << D3_TABLE_BITS; // 8192 (128 KB)
const D3_TABLE_MASK: usize = D3_TABLE_SIZE - 1;

const HASH_MULT: u64 = 0x517c_c1b7_2722_0a95;

// D2Entry meta (u32):
// bits 0..10:  child_id (1..=1023 if has_children; 0 = leaf)
// bits 10..16: key_len (3..=63; 0 = empty slot)
// bit  16:     is_suffix
// bit  17:     has_wildcard
// bit  18:     is_exception
// bit  19:     has_evicted
const D2_FLAG_IS_SUFFIX: u32 = 1 << 16;
const D2_FLAG_HAS_WILDCARD: u32 = 1 << 17;
const D2_FLAG_IS_EXCEPTION: u32 = 1 << 18;
const D2_FLAG_HAS_EVICTED: u32 = 1 << 19;

// D3Entry meta (u32):
// bits 0..10:  parent_id (1..=1023; 0 = empty slot)
// bits 10..20: child_id (1..=1023 if has_children; 0 = leaf)
// bits 20..26: label_len (1..=63)
// bit  26:     is_suffix
// bit  27:     has_wildcard
// bit  28:     is_exception
// bit  29:     has_evicted
const D3_FLAG_IS_SUFFIX: u32 = 1 << 26;
const D3_FLAG_HAS_WILDCARD: u32 = 1 << 27;
const D3_FLAG_IS_EXCEPTION: u32 = 1 << 28;
const D3_FLAG_HAS_EVICTED: u32 = 1 << 29;

#[inline]
fn pack8(b: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = b.len().min(8);
    buf[..n].copy_from_slice(&b[..n]);
    u64::from_le_bytes(buf)
}

#[inline]
fn pack4(b: &[u8]) -> u32 {
    let mut buf = [0u8; 4];
    let n = b.len().min(4);
    buf[..n].copy_from_slice(&b[..n]);
    u32::from_le_bytes(buf)
}

#[inline]
fn hash_key(parent: u16, key: &[u8], bits: u32) -> (usize, usize) {
    let len = key.len();
    let mask = (1usize << bits) - 1;
    let (w0, w1, w2) = if len <= 8 {
        (pack8(key), 0u64, 0u64)
    } else if len <= 12 {
        (pack8(&key[..8]), pack4(&key[8..]) as u64, 0u64)
    } else if len <= 16 {
        (pack8(&key[..8]), pack8(&key[len - 8..]), 0u64)
    } else {
        (pack8(&key[..8]), pack8(&key[len - 8..]), pack8(&key[8..16]))
    };
    let p = parent as u64;
    let x = w0
        ^ w1.rotate_left(13)
        ^ w2.rotate_left(29)
        ^ (p << 17)
        ^ (p << 41)
        ^ ((len as u64) << 56);
    let mut h = x.wrapping_mul(HASH_MULT);
    h ^= h >> 29;
    let s1 = ((h >> (64 - bits)) as usize) & mask;
    let s2 = ((h >> (64 - 2 * bits)) as usize) & mask;
    (s1, s2)
}

fn cuckoo_insert<T: Copy>(
    table: &mut [T],
    occupied: &mut [bool],
    table_slots: &mut [(usize, usize)],
    items: Vec<(T, usize, usize)>,
) -> Vec<bool> {
    let mut deferred = Vec::new();
    for (entry, s1, s2) in items {
        if !occupied[s1] {
            table[s1] = entry;
            occupied[s1] = true;
            table_slots[s1] = (s1, s2);
        } else {
            deferred.push((entry, s1, s2));
        }
    }

    for (entry, s1, s2) in deferred {
        if !occupied[s2] {
            table[s2] = entry;
            occupied[s2] = true;
            table_slots[s2] = (s1, s2);
            continue;
        }
        let mut cur_entry = entry;
        let mut cur_slots = (s1, s2);
        let mut prev_slot = usize::MAX;
        let mut placed = false;
        for _ in 0..2048 {
            if !occupied[cur_slots.0] {
                table[cur_slots.0] = cur_entry;
                occupied[cur_slots.0] = true;
                table_slots[cur_slots.0] = cur_slots;
                placed = true;
                break;
            }
            if !occupied[cur_slots.1] {
                table[cur_slots.1] = cur_entry;
                occupied[cur_slots.1] = true;
                table_slots[cur_slots.1] = cur_slots;
                placed = true;
                break;
            }
            let target = if prev_slot == cur_slots.0 {
                cur_slots.1
            } else {
                cur_slots.0
            };
            std::mem::swap(&mut cur_entry, &mut table[target]);
            std::mem::swap(&mut cur_slots, &mut table_slots[target]);
            prev_slot = target;
        }
        assert!(placed, "cuckoo insertion failed");
    }

    let mut has_evicted = vec![false; table.len()];
    for idx in 0..table.len() {
        if occupied[idx] && idx != table_slots[idx].0 {
            let s1 = table_slots[idx].0;
            assert!(occupied[s1], "evicted item's s1 unexpectedly empty");
            has_evicted[s1] = true;
        }
    }
    has_evicted
}

fn main() {
    println!("cargo:rerun-if-changed=psl_rules.txt");
    let rules_text = fs::read_to_string("psl_rules.txt").expect("failed to read psl_rules.txt");

    let mut root = TrieNode::default();

    for line in rules_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (is_exception, is_wildcard, domain) = if let Some(rest) = line.strip_prefix('!') {
            (true, false, rest)
        } else if let Some(rest) = line.strip_prefix("*.") {
            (false, true, rest)
        } else {
            (false, false, line)
        };

        let mut cur = &mut root;
        for label in domain.rsplit('.') {
            cur = cur.children.entry(label.as_bytes().to_vec()).or_default();
        }
        if is_exception {
            cur.is_exception = true;
        } else if is_wildcard {
            cur.has_wildcard = true;
        } else {
            cur.is_suffix = true;
        }
    }

    // Invariant 1: Every root TLD is a plain public suffix (not an exception).
    // Invariant 2: Every wildcard root TLD is a 2-letter lowercase ASCII TLD with unique (b0 & 31).
    let mut wc_tld2 = [0u16; 32];
    for (tld, tc) in &root.children {
        assert!(
            tc.is_suffix && !tc.is_exception,
            "root TLD {:?} violates is_suffix && !is_exception invariant",
            String::from_utf8_lossy(tld)
        );
        if tc.has_wildcard {
            assert_eq!(
                tld.len(),
                2,
                "wildcard root TLD {:?} is not 2 bytes",
                String::from_utf8_lossy(tld)
            );
            let slot = (tld[0] & 31) as usize;
            let packed = u16::from_le_bytes([tld[0], tld[1]]);
            assert_eq!(
                wc_tld2[slot], 0,
                "wildcard root TLD collision at slot {slot}"
            );
            wc_tld2[slot] = packed;
            // Verify any child under a wildcard TLD is an exception or suffix (handled cleanly).
            for (l2, c2) in &tc.children {
                assert!(
                    c2.is_exception || c2.is_suffix,
                    "unexpected non-suffix/non-exception child {:?}.{:?} under wildcard TLD",
                    String::from_utf8_lossy(l2),
                    String::from_utf8_lossy(tld)
                );
            }
        }
    }

    #[derive(Clone, Copy)]
    struct Entry {
        w0: u64,
        // For len <= 12: inline bytes key[8..len] (zero-padded u32).
        // For len > 12: byte offset into TAILS for key[8..len].
        extra: u32,
        meta: u32,
    }

    let mut tails: Vec<u8> = Vec::with_capacity(12_000);
    let mut tail_offsets: HashMap<Vec<u8>, u32> = HashMap::new();

    let mut intern_tail = |tail: &[u8]| -> u32 {
        if let Some(&off) = tail_offsets.get(tail) {
            return off;
        }
        let off = u32::try_from(tails.len()).expect("tails blob overflow");
        tails.extend_from_slice(tail);
        tail_offsets.insert(tail.to_vec(), off);
        off
    };

    let mut next_id: u16 = 1;
    let mut queue: VecDeque<(&TrieNode, u16)> = VecDeque::new();
    let mut d2_items: Vec<(Entry, usize, usize)> = Vec::new();
    let mut d3_items: Vec<(Entry, usize, usize)> = Vec::new();

    // Depth-2 rules keyed directly by `"label2.tld"`.
    for (tld, tc) in &root.children {
        for (l2, c2) in &tc.children {
            let mut key = Vec::with_capacity(l2.len() + 1 + tld.len());
            key.extend_from_slice(l2);
            key.push(b'.');
            key.extend_from_slice(tld);

            let has_children = !c2.children.is_empty();
            let cid = if has_children {
                let id = next_id;
                next_id += 1;
                assert!(id < 1024, "internal node id overflow 10 bits");
                queue.push_back((c2, id));
                id
            } else {
                0
            };

            let len = key.len();
            assert!((3..64).contains(&len), "d2 key len out of range: {len}");
            let mut meta: u32 = (cid as u32) | ((len as u32) << 10);
            if c2.is_suffix {
                meta |= D2_FLAG_IS_SUFFIX;
            }
            if c2.has_wildcard {
                meta |= D2_FLAG_HAS_WILDCARD;
            }
            if c2.is_exception {
                meta |= D2_FLAG_IS_EXCEPTION;
            }

            let w0 = pack8(&key);
            let extra = if len <= 8 {
                0
            } else if len <= 12 {
                pack4(&key[8..])
            } else {
                intern_tail(&key[8..])
            };

            let (s1, s2) = hash_key(0, &key, D2_TABLE_BITS);
            d2_items.push((Entry { w0, extra, meta }, s1, s2));
        }
    }

    // Depth >= 3 rules keyed by `(parent_id, label)`.
    while let Some((node, parent_id)) = queue.pop_front() {
        for (label, child) in &node.children {
            let has_children = !child.children.is_empty();
            let cid = if has_children {
                let id = next_id;
                next_id += 1;
                assert!(id < 1024, "internal node id overflow 10 bits");
                queue.push_back((child, id));
                id
            } else {
                0
            };

            let len = label.len();
            assert!((1..64).contains(&len), "d3 label len out of range: {len}");
            let mut meta: u32 = (parent_id as u32) | ((cid as u32) << 10) | ((len as u32) << 20);
            if child.is_suffix {
                meta |= D3_FLAG_IS_SUFFIX;
            }
            if child.has_wildcard {
                meta |= D3_FLAG_HAS_WILDCARD;
            }
            if child.is_exception {
                meta |= D3_FLAG_IS_EXCEPTION;
            }

            let w0 = pack8(label);
            let extra = if len <= 8 {
                0
            } else if len <= 12 {
                pack4(&label[8..])
            } else {
                intern_tail(&label[8..])
            };

            let (s1, s2) = hash_key(parent_id, label, D3_TABLE_BITS);
            d3_items.push((Entry { w0, extra, meta }, s1, s2));
        }
    }

    // Pad tails by 8 zero bytes so 13..=16 B tail checks can do a single unaligned u64 load.
    tails.extend_from_slice(&[0u8; 8]);

    let empty = Entry {
        w0: 0,
        extra: 0,
        meta: 0,
    };

    // Prioritize shorter keys in s1 (common ccTLD suffixes like co.uk, com.au, co.jp).
    d2_items.sort_by_key(|&(e, _, _)| (e.meta >> 10) & 0x3F);

    let mut d2_table = vec![empty; D2_TABLE_SIZE];
    let mut d2_occ = vec![false; D2_TABLE_SIZE];
    let mut d2_slots = vec![(0usize, 0usize); D2_TABLE_SIZE];
    let d2_evicted = cuckoo_insert(&mut d2_table, &mut d2_occ, &mut d2_slots, d2_items);
    for (e, &ev) in d2_table.iter_mut().zip(d2_evicted.iter()) {
        if ev {
            e.meta |= D2_FLAG_HAS_EVICTED;
        }
    }

    let mut d3_table = vec![empty; D3_TABLE_SIZE];
    let mut d3_occ = vec![false; D3_TABLE_SIZE];
    let mut d3_slots = vec![(0usize, 0usize); D3_TABLE_SIZE];
    let d3_evicted = cuckoo_insert(&mut d3_table, &mut d3_occ, &mut d3_slots, d3_items);
    for (e, &ev) in d3_table.iter_mut().zip(d3_evicted.iter()) {
        if ev {
            e.meta |= D3_FLAG_HAS_EVICTED;
        }
    }

    let out_dir = env::var_os("OUT_DIR").unwrap();
    let dest_path = Path::new(&out_dir).join("psl_table.rs");
    let mut out = BufWriter::new(File::create(dest_path).unwrap());

    writeln!(out, "const D2_TABLE_BITS: u32 = {D2_TABLE_BITS};").unwrap();
    writeln!(out, "const D2_TABLE_MASK: usize = {D2_TABLE_MASK};").unwrap();
    writeln!(out, "const D3_TABLE_BITS: u32 = {D3_TABLE_BITS};").unwrap();
    writeln!(out, "const D3_TABLE_MASK: usize = {D3_TABLE_MASK};").unwrap();

    writeln!(out, "static WC_TLD2: [u16; 32] = [").unwrap();
    for chunk in wc_tld2.chunks(16) {
        write!(out, "    ").unwrap();
        for &v in chunk {
            write!(out, "{v},").unwrap();
        }
        writeln!(out).unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(out, "static TAILS: [u8; {}] = [", tails.len()).unwrap();
    for chunk in tails.chunks(24) {
        write!(out, "    ").unwrap();
        for b in chunk {
            write!(out, "{b},").unwrap();
        }
        writeln!(out).unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(out, "static D2_TABLE: [Entry; {D2_TABLE_SIZE}] = [").unwrap();
    for e in &d2_table {
        writeln!(
            out,
            "    Entry {{ w0: {}, extra: {}, meta: {} }},",
            e.w0, e.extra, e.meta
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(out, "static D3_TABLE: [Entry; {D3_TABLE_SIZE}] = [").unwrap();
    for e in &d3_table {
        writeln!(
            out,
            "    Entry {{ w0: {}, extra: {}, meta: {} }},",
            e.w0, e.extra, e.meta
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();
}
