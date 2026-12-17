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

const D2_BUCKETS: usize = 1024;
const D2_BUCKET_MASK: usize = D2_BUCKETS - 1;
const D3_BUCKETS: usize = 512;
const D3_BUCKET_MASK: usize = D3_BUCKETS - 1;
const BUCKET_SLOTS: usize = 14;

const K1: u64 = 0xa076_1d64_78bd_642f;
const K2: u64 = 0xe703_7ed1_a0b4_28db;
const K3: u64 = 0x8ebc_6af0_9c88_c6e3;

#[inline(always)]
fn wymix(a: u64, b: u64) -> u64 {
    let r = (a as u128).wrapping_mul(b as u128);
    (r as u64) ^ ((r >> 64) as u64)
}

#[inline(always)]
fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline(always)]
fn read_u64_le(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

#[inline(always)]
fn pack_le8(b: &[u8]) -> u64 {
    let len = b.len();
    if len >= 8 {
        read_u64_le(b, 0)
    } else if len >= 4 {
        let lo = read_u32_le(b, 0) as u64;
        let hi = read_u32_le(b, len - 4) as u64;
        lo | (hi << ((len - 4) * 8))
    } else if len > 0 {
        let mut v = b[0] as u64;
        if len >= 2 {
            v |= (b[1] as u64) << 8;
        }
        if len == 3 {
            v |= (b[2] as u64) << 16;
        }
        v
    } else {
        0
    }
}

#[inline(always)]
fn hash_d2(b: &[u8], seed: u64) -> (u64, u64) {
    let len = b.len();
    if len <= 16 {
        let d = len - 4;
        let a = (read_u32_le(b, 0) as u64) | ((read_u32_le(b, d.min(4)) as u64) << 32);
        let c = (read_u32_le(b, d.saturating_sub(4)) as u64) | ((read_u32_le(b, d) as u64) << 32);
        let h = wymix(a ^ seed, c ^ (len as u64).wrapping_mul(K1) ^ K2);
        (h, a)
    } else {
        let a = read_u64_le(b, 0);
        let mut h = wymix(a ^ seed, (len as u64).wrapping_mul(K1) ^ K2);
        let mut i = 8;
        while i + 8 <= len {
            h = wymix(h ^ read_u64_le(b, i), K3);
            i += 8;
        }
        if i < len {
            h = wymix(h ^ read_u64_le(b, len - 8), K2);
        }
        (h, a)
    }
}

#[inline(always)]
fn hash_d3(parent_id: u16, b: &[u8], seed: u64) -> (u64, u64) {
    let len = b.len();
    let p = ((parent_id as u64) << 16) ^ (len as u64);
    if len <= 8 {
        let inline = pack_le8(b);
        let h = wymix(inline ^ seed, p.wrapping_mul(K1) ^ K2);
        (h, inline)
    } else if len <= 16 {
        let a = read_u64_le(b, 0);
        let c = read_u64_le(b, len - 8);
        let h = wymix(a ^ seed, c ^ p.wrapping_mul(K1) ^ K2);
        (h, a)
    } else {
        let a = read_u64_le(b, 0);
        let mut h = wymix(a ^ seed, p.wrapping_mul(K1) ^ K2);
        let mut i = 8;
        while i + 8 <= len {
            h = wymix(h ^ read_u64_le(b, i), K3);
            i += 8;
        }
        if i < len {
            h = wymix(h ^ read_u64_le(b, len - 8), K2);
        }
        (h, a)
    }
}

#[inline(always)]
fn tag_from_hash(h: u64) -> u8 {
    let t = (h >> 56) as u8;
    if t == 0 { 1 } else { t }
}

#[inline(always)]
fn bloom_mask_from_hash(h: u64) -> u64 {
    (1u64 << ((h >> 16) & 63)) | (1u64 << ((h >> 22) & 63))
}

struct D2Raw {
    key: Vec<u8>,
    inline: u64,
    off: u16,
    child_idx: u16,
    len: u8,
    flags: u8,
}

struct D2InternalRaw {
    word: u64,
    meta: u32,
    d3_parent_id: u16,
}

struct D3Raw {
    parent_id: u16,
    id: u16,
    label: Vec<u8>,
    inline: u64,
    off: u16,
    len: u8,
    flags: u8,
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

    // Verify Depth-1 (TLD) invariants and collect wildcard TLDs.
    let mut wildcard_tld2: Vec<u16> = Vec::new();
    for (tld, node) in &root.children {
        assert!(
            node.is_suffix && !node.is_exception,
            "unexpected non-suffix or exception TLD: {:?}",
            String::from_utf8_lossy(tld)
        );
        if node.has_wildcard {
            assert!(
                tld.len() == 2 && tld[0].is_ascii_lowercase() && tld[1].is_ascii_lowercase(),
                "wildcard TLD is not 2-byte lowercase ASCII: {:?}",
                String::from_utf8_lossy(tld)
            );
            wildcard_tld2.push(u16::from_le_bytes([tld[0], tld[1]]));
        }
    }
    wildcard_tld2.sort_unstable();

    // Collect Depth-2 nodes, Depth-2 internal side table, and Depth-3+ edges.
    let mut d2_long_blob: Vec<u8> = Vec::with_capacity(20_000);
    let mut d2_long_map: HashMap<Vec<u8>, u16> = HashMap::new();
    let mut intern_d2_tail = |key: &[u8]| -> u16 {
        if key.len() <= 8 {
            return 0;
        }
        let tail = &key[8..];
        if let Some(&off) = d2_long_map.get(tail) {
            return off;
        }
        let off = u16::try_from(d2_long_blob.len()).expect("d2_long_blob > u16::MAX");
        d2_long_blob.extend_from_slice(tail);
        d2_long_map.insert(tail.to_vec(), off);
        off
    };

    let mut d3_long_blob: Vec<u8> = Vec::with_capacity(12_000);
    let mut d3_long_map: HashMap<Vec<u8>, u16> = HashMap::new();
    let mut intern_d3_tail = |label: &[u8]| -> u16 {
        if label.len() <= 8 {
            return 0;
        }
        let tail = &label[8..];
        if let Some(&off) = d3_long_map.get(tail) {
            return off;
        }
        let off = u16::try_from(d3_long_blob.len()).expect("d3_long_blob > u16::MAX");
        d3_long_blob.extend_from_slice(tail);
        d3_long_map.insert(tail.to_vec(), off);
        off
    };

    let mut d2_items: Vec<D2Raw> = Vec::with_capacity(6000);
    let mut d2_internals: Vec<D2InternalRaw> = Vec::with_capacity(400);
    let mut d3_items: Vec<D3Raw> = Vec::with_capacity(4000);
    let mut next_d3_id: u16 = 0;

    // Record (internal_idx, d3_parent_id, list of child labels) so we can build Bloom filters
    // after choosing the D3 hash seed.
    let mut d2_bloom_jobs: Vec<(usize, u16, Vec<Vec<u8>>)> = Vec::new();

    let mut d2_min_len = usize::MAX;
    let mut d2_max_len = 0usize;

    for (tld, tld_node) in &root.children {
        for (l2, d2_node) in &tld_node.children {
            let mut key = Vec::with_capacity(l2.len() + 1 + tld.len());
            key.extend_from_slice(l2);
            key.push(b'.');
            key.extend_from_slice(tld);

            assert!(key.len() >= 4, "d2 key shorter than 4 bytes");
            d2_min_len = d2_min_len.min(key.len());
            d2_max_len = d2_max_len.max(key.len());

            let has_children = !d2_node.children.is_empty();
            let flags = (d2_node.is_suffix as u8)
                | ((d2_node.has_wildcard as u8) << 1)
                | ((d2_node.is_exception as u8) << 2)
                | ((has_children as u8) << 3);

            let child_idx = if has_children {
                let idx = u16::try_from(d2_internals.len()).expect("too many d2 internals");
                if d2_node.children.len() == 1 {
                    let (ch_lbl, ch_node) = d2_node.children.iter().next().unwrap();
                    if ch_lbl.len() <= 8 {
                        let ch_has_children = !ch_node.children.is_empty();
                        let ch_id = if ch_has_children {
                            let id = next_d3_id;
                            next_d3_id = next_d3_id.checked_add(1).expect("d3 id overflow");
                            // Enqueue grandchildren (depth 4+) into d3_items
                            let mut q: VecDeque<(&TrieNode, u16)> = VecDeque::new();
                            q.push_back((ch_node, id));
                            while let Some((n, pid)) = q.pop_front() {
                                for (lbl, c) in &n.children {
                                    let cid = next_d3_id;
                                    next_d3_id = next_d3_id.checked_add(1).expect("d3 id overflow");
                                    let c_has_ch = !c.children.is_empty();
                                    let c_flags = (c.is_suffix as u8)
                                        | ((c.has_wildcard as u8) << 1)
                                        | ((c.is_exception as u8) << 2)
                                        | ((c_has_ch as u8) << 3);
                                    let off = intern_d3_tail(lbl);
                                    d3_items.push(D3Raw {
                                        parent_id: pid,
                                        id: cid,
                                        label: lbl.clone(),
                                        inline: pack_le8(lbl),
                                        off,
                                        len: u8::try_from(lbl.len()).expect("d3 label > 255"),
                                        flags: c_flags,
                                    });
                                    if c_has_ch {
                                        q.push_back((c, cid));
                                    }
                                }
                            }
                            id
                        } else {
                            0
                        };

                        let meta = 1u32
                            | ((ch_node.is_suffix as u32) << 1)
                            | ((ch_node.has_wildcard as u32) << 2)
                            | ((ch_node.is_exception as u32) << 3)
                            | ((ch_has_children as u32) << 4)
                            | ((ch_lbl.len() as u32) << 8)
                            | ((ch_id as u32) << 16);

                        d2_internals.push(D2InternalRaw {
                            word: pack_le8(ch_lbl),
                            meta,
                            d3_parent_id: 0,
                        });
                        idx
                    } else {
                        // Single child > 8 bytes: use Bloom + D3 table
                        let pid = next_d3_id;
                        next_d3_id = next_d3_id.checked_add(1).expect("d3 id overflow");
                        let child_labels: Vec<Vec<u8>> = d2_node.children.keys().cloned().collect();
                        d2_bloom_jobs.push((idx as usize, pid, child_labels));
                        d2_internals.push(D2InternalRaw {
                            word: 0,
                            meta: 0,
                            d3_parent_id: pid,
                        });
                        let mut q: VecDeque<(&TrieNode, u16)> = VecDeque::new();
                        q.push_back((d2_node, pid));
                        while let Some((n, cur_pid)) = q.pop_front() {
                            for (lbl, c) in &n.children {
                                let cid = next_d3_id;
                                next_d3_id = next_d3_id.checked_add(1).expect("d3 id overflow");
                                let c_has_ch = !c.children.is_empty();
                                let c_flags = (c.is_suffix as u8)
                                    | ((c.has_wildcard as u8) << 1)
                                    | ((c.is_exception as u8) << 2)
                                    | ((c_has_ch as u8) << 3);
                                let off = intern_d3_tail(lbl);
                                d3_items.push(D3Raw {
                                    parent_id: cur_pid,
                                    id: cid,
                                    label: lbl.clone(),
                                    inline: pack_le8(lbl),
                                    off,
                                    len: u8::try_from(lbl.len()).expect("d3 label > 255"),
                                    flags: c_flags,
                                });
                                if c_has_ch {
                                    q.push_back((c, cid));
                                }
                            }
                        }
                        idx
                    }
                } else {
                    // Multiple children: use 64-bit Bloom + D3 table
                    let pid = next_d3_id;
                    next_d3_id = next_d3_id.checked_add(1).expect("d3 id overflow");
                    let child_labels: Vec<Vec<u8>> = d2_node.children.keys().cloned().collect();
                    d2_bloom_jobs.push((idx as usize, pid, child_labels));
                    d2_internals.push(D2InternalRaw {
                        word: 0,
                        meta: 0,
                        d3_parent_id: pid,
                    });
                    let mut q: VecDeque<(&TrieNode, u16)> = VecDeque::new();
                    q.push_back((d2_node, pid));
                    while let Some((n, cur_pid)) = q.pop_front() {
                        for (lbl, c) in &n.children {
                            let cid = next_d3_id;
                            next_d3_id = next_d3_id.checked_add(1).expect("d3 id overflow");
                            let c_has_ch = !c.children.is_empty();
                            let c_flags = (c.is_suffix as u8)
                                | ((c.has_wildcard as u8) << 1)
                                | ((c.is_exception as u8) << 2)
                                | ((c_has_ch as u8) << 3);
                            let off = intern_d3_tail(lbl);
                            d3_items.push(D3Raw {
                                parent_id: cur_pid,
                                id: cid,
                                label: lbl.clone(),
                                inline: pack_le8(lbl),
                                off,
                                len: u8::try_from(lbl.len()).expect("d3 label > 255"),
                                flags: c_flags,
                            });
                            if c_has_ch {
                                q.push_back((c, cid));
                            }
                        }
                    }
                    idx
                }
            } else {
                0
            };

            let off = intern_d2_tail(&key);
            let (_, inline) = hash_d2(&key, 0);
            let len = u8::try_from(key.len()).expect("d2 key > 255");
            d2_items.push(D2Raw {
                key,
                inline,
                off,
                child_idx,
                len,
                flags,
            });
        }
    }

    // Find a seed for D2_BUCKETS with max occupancy <= BUCKET_SLOTS (14).
    let (d2_seed, d2_grouped) = {
        let mut found = None;
        for s in 1u64..100_000 {
            let seed = s.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ K1;
            let mut counts = [0usize; D2_BUCKETS];
            let mut ok = true;
            for item in &d2_items {
                let (h, _) = hash_d2(&item.key, seed);
                let b = (h as usize) & D2_BUCKET_MASK;
                counts[b] += 1;
                if counts[b] > BUCKET_SLOTS {
                    ok = false;
                    break;
                }
            }
            if ok {
                let mut grouped: Vec<Vec<(u8, usize)>> = vec![Vec::new(); D2_BUCKETS];
                for (i, item) in d2_items.iter().enumerate() {
                    let (h, _) = hash_d2(&item.key, seed);
                    let b = (h as usize) & D2_BUCKET_MASK;
                    grouped[b].push((tag_from_hash(h), i));
                }
                found = Some((seed, grouped));
                break;
            }
        }
        found.expect("failed to find D2 bucket seed")
    };

    // Build D2_BUCKETS and dense D2_ENTRIES.
    let mut d2_buckets: Vec<([u8; BUCKET_SLOTS], u16)> = Vec::with_capacity(D2_BUCKETS);
    let mut d2_dense_order: Vec<usize> = Vec::with_capacity(d2_items.len());
    for group in &d2_grouped {
        let base = u16::try_from(d2_dense_order.len()).expect("d2_dense overflow");
        let mut tags = [0u8; BUCKET_SLOTS];
        for (slot, &(tag, idx)) in group.iter().enumerate() {
            tags[slot] = tag;
            d2_dense_order.push(idx);
        }
        d2_buckets.push((tags, base));
    }

    // Find a seed for D3_BUCKETS with max occupancy <= BUCKET_SLOTS (14).
    let (d3_seed, d3_grouped) = {
        let mut found = None;
        for s in 1u64..100_000 {
            let seed = s.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ K2;
            let mut counts = [0usize; D3_BUCKETS];
            let mut ok = true;
            for item in &d3_items {
                let (h, _) = hash_d3(item.parent_id, &item.label, seed);
                let b = (h as usize) & D3_BUCKET_MASK;
                counts[b] += 1;
                if counts[b] > BUCKET_SLOTS {
                    ok = false;
                    break;
                }
            }
            if ok {
                let mut grouped: Vec<Vec<(u8, usize)>> = vec![Vec::new(); D3_BUCKETS];
                for (i, item) in d3_items.iter().enumerate() {
                    let (h, _) = hash_d3(item.parent_id, &item.label, seed);
                    let b = (h as usize) & D3_BUCKET_MASK;
                    grouped[b].push((tag_from_hash(h), i));
                }
                found = Some((seed, grouped));
                break;
            }
        }
        found.expect("failed to find D3 bucket seed")
    };

    // Populate 64-bit mini-Bloom filters for D2Internal Mode 1 using d3_seed.
    for (idx, pid, child_labels) in d2_bloom_jobs {
        let mut bloom = 0u64;
        if child_labels.len() > 24 {
            bloom = u64::MAX;
        } else {
            for lbl in &child_labels {
                let (h, _) = hash_d3(pid, lbl, d3_seed);
                bloom |= bloom_mask_from_hash(h);
            }
        }
        d2_internals[idx].word = bloom;
    }

    // Build D3_BUCKETS and dense D3_ENTRIES.
    let mut d3_buckets: Vec<([u8; BUCKET_SLOTS], u16)> = Vec::with_capacity(D3_BUCKETS);
    let mut d3_dense_order: Vec<usize> = Vec::with_capacity(d3_items.len());
    for group in &d3_grouped {
        let base = u16::try_from(d3_dense_order.len()).expect("d3_dense overflow");
        let mut tags = [0u8; BUCKET_SLOTS];
        for (slot, &(tag, idx)) in group.iter().enumerate() {
            tags[slot] = tag;
            d3_dense_order.push(idx);
        }
        d3_buckets.push((tags, base));
    }

    // Emit psl_table.rs
    let out_dir = env::var_os("OUT_DIR").unwrap();
    let dest_path = Path::new(&out_dir).join("psl_table.rs");
    let mut out = BufWriter::new(File::create(dest_path).unwrap());

    writeln!(out, "const D2_SEED: u64 = {d2_seed:#x};").unwrap();
    writeln!(out, "const D3_SEED: u64 = {d3_seed:#x};").unwrap();
    writeln!(out, "const D2_MIN_LEN: usize = {d2_min_len};").unwrap();
    writeln!(out, "const D2_MAX_LEN: usize = {d2_max_len};").unwrap();
    writeln!(out, "const D2_BUCKET_MASK: usize = {D2_BUCKET_MASK};").unwrap();
    writeln!(out, "const D3_BUCKET_MASK: usize = {D3_BUCKET_MASK};").unwrap();

    writeln!(out, "#[inline(always)]").unwrap();
    writeln!(out, "fn is_wildcard_tld2(tld: u16) -> bool {{").unwrap();
    write!(out, "    ").unwrap();
    for (i, &w) in wildcard_tld2.iter().enumerate() {
        if i > 0 {
            write!(out, " | ").unwrap();
        }
        write!(out, "(tld == {w:#x})").unwrap();
    }
    writeln!(out).unwrap();
    writeln!(out, "}}").unwrap();

    writeln!(
        out,
        "static D2_BUCKETS: [TagBucket; {}] = [",
        d2_buckets.len()
    )
    .unwrap();
    for (tags, base) in &d2_buckets {
        writeln!(out, "    TagBucket {{ tags: {tags:?}, base: {base} }},").unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(
        out,
        "static D2_ENTRIES: [D2Entry; {}] = [",
        d2_dense_order.len()
    )
    .unwrap();
    for &idx in &d2_dense_order {
        let e = &d2_items[idx];
        writeln!(
            out,
            "    D2Entry {{ inline: {}, off: {}, child_idx: {}, len: {}, flags: {} }},",
            e.inline, e.off, e.child_idx, e.len, e.flags
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(
        out,
        "static D2_LONG_STRINGS: [u8; {}] = [",
        d2_long_blob.len()
    )
    .unwrap();
    for chunk in d2_long_blob.chunks(24) {
        write!(out, "    ").unwrap();
        for b in chunk {
            write!(out, "{b},").unwrap();
        }
        writeln!(out).unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(
        out,
        "static D2_INTERNAL: [D2Internal; {}] = [",
        d2_internals.len()
    )
    .unwrap();
    for i in &d2_internals {
        writeln!(
            out,
            "    D2Internal {{ word: {}, meta: {}, d3_parent_id: {}, _pad: 0 }},",
            i.word, i.meta, i.d3_parent_id
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(
        out,
        "static D3_BUCKETS: [TagBucket; {}] = [",
        d3_buckets.len()
    )
    .unwrap();
    for (tags, base) in &d3_buckets {
        writeln!(out, "    TagBucket {{ tags: {tags:?}, base: {base} }},").unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(
        out,
        "static D3_ENTRIES: [D3Entry; {}] = [",
        d3_dense_order.len()
    )
    .unwrap();
    for &idx in &d3_dense_order {
        let e = &d3_items[idx];
        writeln!(
            out,
            "    D3Entry {{ inline: {}, parent_id: {}, id: {}, off: {}, len: {}, flags: {} }},",
            e.inline, e.parent_id, e.id, e.off, e.len, e.flags
        )
        .unwrap();
    }
    writeln!(out, "];").unwrap();

    writeln!(
        out,
        "static D3_LONG_STRINGS: [u8; {}] = [",
        d3_long_blob.len()
    )
    .unwrap();
    for chunk in d3_long_blob.chunks(24) {
        write!(out, "    ").unwrap();
        for b in chunk {
            write!(out, "{b},").unwrap();
        }
        writeln!(out).unwrap();
    }
    writeln!(out, "];").unwrap();
}
