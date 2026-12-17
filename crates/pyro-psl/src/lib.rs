//! Public suffix list lookups using a build-time 2-label direct hash table + depth-3+ hash-trie.

include!(concat!(env!("OUT_DIR"), "/psl_table.rs"));

const HASH_MULT: u64 = 0x517c_c1b7_2722_0a95;

// D2Entry meta (u32):
// bits 0..10:  child_id (1..=1023 if has_children; 0 = leaf)
// bits 10..16: key_len (3..=63; 0 = empty slot)
// bit  16:     is_suffix
// bit  17:     has_wildcard
// bit  18:     is_exception
// bit  19:     has_evicted
const D2_LEN_MASK: u32 = 0x3F << 10;
const D2_FLAG_IS_SUFFIX: u32 = 1 << 16;
const D2_FLAG_HAS_WILDCARD: u32 = 1 << 17;
const D2_FLAG_IS_EXCEPTION: u32 = 1 << 18;
const D2_FLAG_HAS_EVICTED: u32 = 1 << 19;
// Any non-zero bit in this mask means the D2 entry has children or a wildcard.
const D2_SPECIAL_MASK: u32 = 0x03FF | D2_FLAG_HAS_WILDCARD;

// D3Entry meta (u32):
// bits 0..10:  parent_id (1..=1023; 0 = empty slot)
// bits 10..20: child_id (1..=1023 if has_children; 0 = leaf)
// bits 20..26: label_len (1..=63)
// bit  26:     is_suffix
// bit  27:     has_wildcard
// bit  28:     is_exception
// bit  29:     has_evicted
const D3_PARENT_AND_LEN_MASK: u32 = 0x03F0_03FF;
const D3_FLAG_IS_SUFFIX: u32 = 1 << 26;
const D3_FLAG_HAS_WILDCARD: u32 = 1 << 27;
const D3_FLAG_IS_EXCEPTION: u32 = 1 << 28;
const D3_FLAG_HAS_EVICTED: u32 = 1 << 29;

#[repr(C)]
#[derive(Copy, Clone)]
struct Entry {
    w0: u64,
    extra: u32,
    meta: u32,
}

/// Unaligned little-endian `u64` load at `ptr.add(off)`.
///
/// # Safety
/// Caller must ensure `off + 8 <= slice.len()`.
#[inline(always)]
unsafe fn load_u64_le(ptr: *const u8, off: usize) -> u64 {
    // SAFETY: caller guarantees 8 readable bytes at `ptr.add(off)`.
    u64::from_le(unsafe { ptr.add(off).cast::<u64>().read_unaligned() })
}

/// Packs a slice of length `0..8` into a zero-padded little-endian `u64`.
#[inline(always)]
fn pack_lt8(b: &[u8]) -> u64 {
    let len = b.len();
    let ptr = b.as_ptr();
    // SAFETY: all accesses are strictly within `0..len`.
    unsafe {
        if len >= 4 {
            let lo = u32::from_le(ptr.cast::<u32>().read_unaligned()) as u64;
            let hi = u32::from_le(ptr.add(len - 4).cast::<u32>().read_unaligned()) as u64;
            lo | (hi << ((len - 4) * 8))
        } else if len >= 2 {
            let lo = u16::from_le(ptr.cast::<u16>().read_unaligned()) as u64;
            let hi = (*ptr.add(len - 1) as u64) << ((len - 1) * 8);
            lo | hi
        } else if len == 1 {
            *ptr as u64
        } else {
            0
        }
    }
}

/// SWAR reverse scan for `b'.'` in `body[..end]` (requiring `end <= body.len()`).
/// Avoids scalar byte loops whenever `body.len() >= 8` by using a masked `load_u64_le(0)`.
#[inline(always)]
fn rfind_dot(body: &[u8], mut i: usize) -> Option<usize> {
    let ptr = body.as_ptr();
    while i >= 8 {
        let base = i - 8;
        // SAFETY: `base + 8 == i <= body.len()`.
        let w = unsafe { load_u64_le(ptr, base) };
        let x = w ^ 0x2e2e_2e2e_2e2e_2e2e;
        let hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        if hz != 0 {
            let label_len = (hz.leading_zeros() >> 3) as usize;
            return Some(i - 1 - label_len);
        }
        i = base;
    }
    if i == 0 {
        return None;
    }
    // `1 <= i <= 7`. If `body.len() >= 8`, load 8 bytes at 0 and mask to the low `i` bytes.
    if body.len() >= 8 {
        // SAFETY: `body.len() >= 8`.
        let w = unsafe { load_u64_le(ptr, 0) };
        let x = w ^ 0x2e2e_2e2e_2e2e_2e2e;
        let mut hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        let shift = (8 - i) * 8;
        hz = (hz << shift) >> shift;
        if hz != 0 {
            return Some(7 - ((hz.leading_zeros() >> 3) as usize));
        }
        return None;
    }
    // `body.len() < 8`: pack into a single zero-padded u64 and SWAR scan.
    // SAFETY: `i <= body.len()`.
    let w = pack_lt8(unsafe { body.get_unchecked(..i) });
    let x = w ^ 0x2e2e_2e2e_2e2e_2e2e;
    let hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
    if hz != 0 {
        return Some(7 - ((hz.leading_zeros() >> 3) as usize));
    }
    None
}

#[inline(always)]
fn matches_tail_13_16(extra: u32, w1: u64, len: usize) -> bool {
    let shift = (16 - len) * 8;
    let tail_from_w1 = w1 >> shift;
    // SAFETY: `extra` is a valid offset into `TAILS` with 8 bytes trailing padding.
    let stored_w = unsafe { load_u64_le(TAILS.as_ptr(), extra as usize) };
    let stored_tail = (stored_w << shift) >> shift;
    tail_from_w1 == stored_tail
}

#[cold]
#[inline(never)]
fn match_tail_gt16(extra: u32, tail: &[u8]) -> bool {
    let off = extra as usize;
    &TAILS[off..off + tail.len()] == tail
}

/// Unified probe of `D2_TABLE` for any key with `len <= 12` given `(w0, extra)`
/// (where `extra == 0` for `len <= 8`).
#[inline(always)]
fn probe_d2_le12(len: usize, w0: u64, extra: u32) -> u32 {
    let x = w0 ^ (extra as u64).rotate_left(13) ^ ((len as u64) << 56);
    let h = x.wrapping_mul(HASH_MULT);
    let expected_len = (len as u32) << 10;
    let s1 = ((h >> (64 - D2_TABLE_BITS)) as usize) & D2_TABLE_MASK;
    // SAFETY: `s1 <= D2_TABLE_MASK < D2_TABLE.len()`.
    let e1 = unsafe { *D2_TABLE.get_unchecked(s1) };
    if e1.w0 == w0 && e1.extra == extra && (e1.meta & D2_LEN_MASK) == expected_len {
        return e1.meta;
    }
    if (e1.meta & D2_FLAG_HAS_EVICTED) == 0 {
        return 0;
    }
    let s2 = ((h >> (64 - 2 * D2_TABLE_BITS)) as usize) & D2_TABLE_MASK;
    // SAFETY: `s2 <= D2_TABLE_MASK < D2_TABLE.len()`.
    let e2 = unsafe { *D2_TABLE.get_unchecked(s2) };
    if e2.w0 == w0 && e2.extra == extra && (e2.meta & D2_LEN_MASK) == expected_len {
        return e2.meta;
    }
    0
}

/// Probes `D2_TABLE` for a key with `13 <= len <= 16` given preloaded `w0` and `w1`.
#[inline(always)]
fn probe_d2_13_16(len: usize, w0: u64, w1: u64) -> u32 {
    let x = w0 ^ w1.rotate_left(13) ^ ((len as u64) << 56);
    let h = x.wrapping_mul(HASH_MULT);
    let expected_len = (len as u32) << 10;
    let s1 = ((h >> (64 - D2_TABLE_BITS)) as usize) & D2_TABLE_MASK;
    // SAFETY: `s1 <= D2_TABLE_MASK < D2_TABLE.len()`.
    let e1 = unsafe { *D2_TABLE.get_unchecked(s1) };
    if e1.w0 == w0
        && (e1.meta & D2_LEN_MASK) == expected_len
        && matches_tail_13_16(e1.extra, w1, len)
    {
        return e1.meta;
    }
    if (e1.meta & D2_FLAG_HAS_EVICTED) == 0 {
        return 0;
    }
    let s2 = ((h >> (64 - 2 * D2_TABLE_BITS)) as usize) & D2_TABLE_MASK;
    // SAFETY: `s2 <= D2_TABLE_MASK < D2_TABLE.len()`.
    let e2 = unsafe { *D2_TABLE.get_unchecked(s2) };
    if e2.w0 == w0
        && (e2.meta & D2_LEN_MASK) == expected_len
        && matches_tail_13_16(e2.extra, w1, len)
    {
        return e2.meta;
    }
    0
}

#[cold]
#[inline(never)]
fn lookup_d2_gt16(key: &[u8]) -> u32 {
    let len = key.len();
    if len >= 64 {
        return 0;
    }
    let ptr = key.as_ptr();
    // SAFETY: `len > 16`.
    let w0 = unsafe { load_u64_le(ptr, 0) };
    let w1 = unsafe { load_u64_le(ptr, len - 8) };
    let w2 = unsafe { load_u64_le(ptr, 8) };
    let x = w0 ^ w1.rotate_left(13) ^ w2.rotate_left(29) ^ ((len as u64) << 56);
    let h = x.wrapping_mul(HASH_MULT);
    let expected_len = (len as u32) << 10;
    let s1 = ((h >> (64 - D2_TABLE_BITS)) as usize) & D2_TABLE_MASK;
    let e1 = D2_TABLE[s1];
    if e1.w0 == w0 && (e1.meta & D2_LEN_MASK) == expected_len && match_tail_gt16(e1.extra, &key[8..])
    {
        return e1.meta;
    }
    if (e1.meta & D2_FLAG_HAS_EVICTED) == 0 {
        return 0;
    }
    let s2 = ((h >> (64 - 2 * D2_TABLE_BITS)) as usize) & D2_TABLE_MASK;
    let e2 = D2_TABLE[s2];
    if e2.w0 == w0 && (e2.meta & D2_LEN_MASK) == expected_len && match_tail_gt16(e2.extra, &key[8..])
    {
        return e2.meta;
    }
    0
}

#[inline(always)]
fn probe_d3_le12(parent: u16, len: usize, w0: u64, extra: u32) -> u32 {
    let p = parent as u64;
    let x = w0 ^ (extra as u64).rotate_left(13) ^ (p << 17) ^ (p << 41) ^ ((len as u64) << 56);
    let h = x.wrapping_mul(HASH_MULT);
    let expected = (parent as u32) | ((len as u32) << 20);
    let s1 = ((h >> (64 - D3_TABLE_BITS)) as usize) & D3_TABLE_MASK;
    // SAFETY: `s1 <= D3_TABLE_MASK < D3_TABLE.len()`.
    let e1 = unsafe { *D3_TABLE.get_unchecked(s1) };
    if e1.w0 == w0 && e1.extra == extra && (e1.meta & D3_PARENT_AND_LEN_MASK) == expected {
        return e1.meta;
    }
    if (e1.meta & D3_FLAG_HAS_EVICTED) == 0 {
        return 0;
    }
    let s2 = ((h >> (64 - 2 * D3_TABLE_BITS)) as usize) & D3_TABLE_MASK;
    // SAFETY: `s2 <= D3_TABLE_MASK < D3_TABLE.len()`.
    let e2 = unsafe { *D3_TABLE.get_unchecked(s2) };
    if e2.w0 == w0 && e2.extra == extra && (e2.meta & D3_PARENT_AND_LEN_MASK) == expected {
        return e2.meta;
    }
    0
}

#[inline(always)]
fn probe_d3_13_16(parent: u16, len: usize, w0: u64, w1: u64) -> u32 {
    let p = parent as u64;
    let x = w0 ^ w1.rotate_left(13) ^ (p << 17) ^ (p << 41) ^ ((len as u64) << 56);
    let h = x.wrapping_mul(HASH_MULT);
    let expected = (parent as u32) | ((len as u32) << 20);
    let s1 = ((h >> (64 - D3_TABLE_BITS)) as usize) & D3_TABLE_MASK;
    // SAFETY: `s1 <= D3_TABLE_MASK < D3_TABLE.len()`.
    let e1 = unsafe { *D3_TABLE.get_unchecked(s1) };
    if e1.w0 == w0
        && (e1.meta & D3_PARENT_AND_LEN_MASK) == expected
        && matches_tail_13_16(e1.extra, w1, len)
    {
        return e1.meta;
    }
    if (e1.meta & D3_FLAG_HAS_EVICTED) == 0 {
        return 0;
    }
    let s2 = ((h >> (64 - 2 * D3_TABLE_BITS)) as usize) & D3_TABLE_MASK;
    // SAFETY: `s2 <= D3_TABLE_MASK < D3_TABLE.len()`.
    let e2 = unsafe { *D3_TABLE.get_unchecked(s2) };
    if e2.w0 == w0
        && (e2.meta & D3_PARENT_AND_LEN_MASK) == expected
        && matches_tail_13_16(e2.extra, w1, len)
    {
        return e2.meta;
    }
    0
}

#[cold]
#[inline(never)]
fn lookup_d3_gt16(parent: u16, label: &[u8]) -> u32 {
    let len = label.len();
    if len >= 64 {
        return 0;
    }
    let ptr = label.as_ptr();
    // SAFETY: `len > 16`.
    let w0 = unsafe { load_u64_le(ptr, 0) };
    let w1 = unsafe { load_u64_le(ptr, len - 8) };
    let w2 = unsafe { load_u64_le(ptr, 8) };
    let p = parent as u64;
    let x = w0
        ^ w1.rotate_left(13)
        ^ w2.rotate_left(29)
        ^ (p << 17)
        ^ (p << 41)
        ^ ((len as u64) << 56);
    let h = x.wrapping_mul(HASH_MULT);
    let expected = (parent as u32) | ((len as u32) << 20);
    let s1 = ((h >> (64 - D3_TABLE_BITS)) as usize) & D3_TABLE_MASK;
    let e1 = D3_TABLE[s1];
    if e1.w0 == w0
        && (e1.meta & D3_PARENT_AND_LEN_MASK) == expected
        && match_tail_gt16(e1.extra, &label[8..])
    {
        return e1.meta;
    }
    if (e1.meta & D3_FLAG_HAS_EVICTED) == 0 {
        return 0;
    }
    let s2 = ((h >> (64 - 2 * D3_TABLE_BITS)) as usize) & D3_TABLE_MASK;
    let e2 = D3_TABLE[s2];
    if e2.w0 == w0
        && (e2.meta & D3_PARENT_AND_LEN_MASK) == expected
        && match_tail_gt16(e2.extra, &label[8..])
    {
        return e2.meta;
    }
    0
}

/// Fused SWAR label split + depth-3+ trie walk.
#[inline(always)]
fn walk_d3(
    body: &[u8],
    mut pos: usize,
    mut cur_id: u16,
    mut cur_wildcard: bool,
    mut current_len: usize,
    mut best_len: usize,
) -> (usize, usize) {
    let ptr = body.as_ptr();
    let mut domain_start_hint = usize::MAX;

    while pos > 0 {
        if cur_id == 0 {
            if cur_wildcard {
                let label_start = match rfind_dot(body, pos) {
                    Some(dot) => dot + 1,
                    None => 0,
                };
                best_len = current_len + 1 + (pos - label_start);
                domain_start_hint = usize::MAX;
            }
            break;
        }

        let end = pos;
        let (next_pos, label_start, label_len, child_meta) = if end >= 8 {
            // SAFETY: `end <= body.len()` and `end >= 8`.
            let w_hi = unsafe { load_u64_le(ptr, end - 8) };
            let x = w_hi ^ 0x2e2e_2e2e_2e2e_2e2e;
            let hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            if hz != 0 {
                let lz = hz.leading_zeros();
                let label_len = (lz >> 3) as usize;
                let w0 = (w_hi >> (56 - lz)) >> 8;
                let next_pos = end - label_len - 1;
                let meta = probe_d3_le12(cur_id, label_len, w0, 0);
                (next_pos, next_pos + 1, label_len, meta)
            } else {
                let (next_pos, label_start) = match rfind_dot(body, end - 8) {
                    Some(dot) => (dot, dot + 1),
                    None => (0, 0),
                };
                let label_len = end - label_start;
                let meta = if label_len <= 12 {
                    // SAFETY: `label_len >= 8` => `label_start + 8 <= end <= body.len()`.
                    let w0 = unsafe { load_u64_le(ptr, label_start) };
                    let extra = ((w_hi >> ((15 - label_len) * 8)) >> 8) as u32;
                    probe_d3_le12(cur_id, label_len, w0, extra)
                } else if label_len <= 16 {
                    let w0 = unsafe { load_u64_le(ptr, label_start) };
                    probe_d3_13_16(cur_id, label_len, w0, w_hi)
                } else {
                    lookup_d3_gt16(cur_id, unsafe { body.get_unchecked(label_start..end) })
                };
                (next_pos, label_start, label_len, meta)
            }
        } else {
            // `1 <= end <= 7`, and `body.len() >= 8` is typical here (since D2 had a dot).
            let w = if body.len() >= 8 {
                let raw = unsafe { load_u64_le(ptr, 0) };
                let shift = (8 - end) * 8;
                (raw << shift) >> shift
            } else {
                pack_lt8(unsafe { body.get_unchecked(..end) })
            };
            let x = w ^ 0x2e2e_2e2e_2e2e_2e2e;
            let hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
            let (next_pos, label_start, label_len, w0) = if hz != 0 {
                let dot = 7 - ((hz.leading_zeros() >> 3) as usize);
                let w0 = (w >> (dot * 8)) >> 8;
                (dot, dot + 1, end - (dot + 1), w0)
            } else {
                (0, 0, end, w)
            };
            (
                next_pos,
                label_start,
                label_len,
                probe_d3_le12(cur_id, label_len, w0, 0),
            )
        };

        if child_meta != 0 {
            if (child_meta & D3_FLAG_IS_EXCEPTION) != 0 {
                best_len = current_len;
                domain_start_hint = label_start;
                break;
            }
            current_len += 1 + label_len;
            if (child_meta & D3_FLAG_IS_SUFFIX) != 0 {
                best_len = current_len;
                domain_start_hint = usize::MAX;
            }
            cur_id = ((child_meta >> 10) & 0x03FF) as u16;
            cur_wildcard = (child_meta & D3_FLAG_HAS_WILDCARD) != 0;
            pos = next_pos;
        } else {
            if cur_wildcard {
                best_len = current_len + 1 + label_len;
                domain_start_hint = usize::MAX;
            } else if best_len == current_len {
                domain_start_hint = label_start;
            }
            break;
        }
    }

    (best_len, domain_start_hint)
}

#[inline(always)]
fn is_wildcard_tld2_u16(tld_u16: u16) -> bool {
    // SAFETY: `(tld_u16 & 31) < 32 == WC_TLD2.len()`.
    unsafe { *WC_TLD2.get_unchecked((tld_u16 & 31) as usize) == tld_u16 }
}

/// Tail-called continuation when a D2 entry has children or a wildcard.
#[inline(never)]
fn finish_special_suffix(
    name: &str,
    body_len: usize,
    pos_before_d2: usize,
    d2_len: usize,
    tld_len: usize,
    d2_meta: u32,
) -> Option<&str> {
    let best_len = if (d2_meta & D2_FLAG_IS_SUFFIX) != 0 {
        d2_len
    } else {
        tld_len
    };
    let cur_id = (d2_meta & 0x03FF) as u16;
    let cur_wildcard = (d2_meta & D2_FLAG_HAS_WILDCARD) != 0;
    let len = if pos_before_d2 == 0 || (cur_id == 0 && !cur_wildcard) {
        best_len
    } else {
        let body = unsafe { name.as_bytes().get_unchecked(..body_len) };
        walk_d3(body, pos_before_d2, cur_id, cur_wildcard, d2_len, best_len).0
    };
    Some(unsafe { name.get_unchecked(body_len - len..body_len) })
}

/// Tail-called continuation when a D2 entry has children or a wildcard.
#[inline(never)]
fn finish_special_domain(
    name: &str,
    body_len: usize,
    pos_before_d2: usize,
    d2_len: usize,
    tld_len: usize,
    d2_meta: u32,
) -> Option<&str> {
    let bytes = name.as_bytes();
    let fqdn = body_len < bytes.len();
    let best_len = if (d2_meta & D2_FLAG_IS_SUFFIX) != 0 {
        d2_len
    } else {
        tld_len
    };
    let cur_id = (d2_meta & 0x03FF) as u16;
    let cur_wildcard = (d2_meta & D2_FLAG_HAS_WILDCARD) != 0;
    let (len, hint) = if pos_before_d2 == 0 || (cur_id == 0 && !cur_wildcard) {
        (best_len, usize::MAX)
    } else {
        let body = unsafe { bytes.get_unchecked(..body_len) };
        walk_d3(body, pos_before_d2, cur_id, cur_wildcard, d2_len, best_len)
    };
    let suffix_len = if fqdn { len + 1 } else { len };
    if suffix_len == 0 || bytes.len() < suffix_len + 2 {
        return None;
    }
    let start = if hint != usize::MAX {
        hint
    } else {
        match rfind_dot(bytes, bytes.len() - suffix_len - 1) {
            Some(dot) => dot + 1,
            None => 0,
        }
    };
    Some(unsafe { name.get_unchecked(start..body_len) })
}

#[inline(never)]
fn finish_special_is_ps(
    body: &[u8],
    pos_before_d2: usize,
    d2_len: usize,
    tld_len: usize,
    d2_meta: u32,
) -> bool {
    let best_len = if (d2_meta & D2_FLAG_IS_SUFFIX) != 0 {
        d2_len
    } else {
        tld_len
    };
    let cur_id = (d2_meta & 0x03FF) as u16;
    let cur_wildcard = (d2_meta & D2_FLAG_HAS_WILDCARD) != 0;
    let len = if pos_before_d2 == 0 || (cur_id == 0 && !cur_wildcard) {
        best_len
    } else {
        walk_d3(body, pos_before_d2, cur_id, cur_wildcard, d2_len, best_len).0
    };
    len == body.len()
}

/// Cold path for `body.len() >= 8` when no dot exists in last 8 bytes (and `body.len() > 16`)
/// or when `d2_len > 16`.
#[cold]
#[inline(never)]
fn lookup_long_fallback(body: &[u8], w_hi: u64) -> (usize, usize) {
    let body_len = body.len();
    let ptr = body.as_ptr();
    let Some(dot1) = rfind_dot(body, body_len) else {
        return (body_len, usize::MAX);
    };
    let tld_len = body_len - 1 - dot1;
    if dot1 == 0 {
        return (tld_len, usize::MAX);
    }
    let (pos_before_d2, d2_start) = match rfind_dot(body, dot1) {
        Some(d) => (d, d + 1),
        None => (0, 0),
    };
    let d2_len = body_len - d2_start;
    let d2_meta = if d2_len <= 12 {
        let w0 = unsafe { load_u64_le(ptr, d2_start) };
        let extra = ((w_hi >> ((15 - d2_len) * 8)) >> 8) as u32;
        probe_d2_le12(d2_len, w0, extra)
    } else if d2_len <= 16 {
        let w0 = unsafe { load_u64_le(ptr, d2_start) };
        probe_d2_13_16(d2_len, w0, w_hi)
    } else {
        lookup_d2_gt16(unsafe { body.get_unchecked(d2_start..body_len) })
    };
    if d2_meta == 0 {
        if tld_len == 2 && is_wildcard_tld2_u16((w_hi >> 48) as u16) {
            return (d2_len, usize::MAX);
        }
        return (tld_len, d2_start);
    }
    if (d2_meta & D2_FLAG_IS_EXCEPTION) != 0 {
        return (tld_len, d2_start);
    }
    let best_len = if (d2_meta & D2_FLAG_IS_SUFFIX) != 0 {
        d2_len
    } else {
        tld_len
    };
    let cur_id = (d2_meta & 0x03FF) as u16;
    let cur_wildcard = (d2_meta & D2_FLAG_HAS_WILDCARD) != 0;
    if pos_before_d2 == 0 || (cur_id == 0 && !cur_wildcard) {
        return (best_len, usize::MAX);
    }
    walk_d3(body, pos_before_d2, cur_id, cur_wildcard, d2_len, best_len)
}

#[cold]
#[inline(never)]
fn suffix_str_long_fallback(name: &str, body_len: usize, w_hi: u64) -> Option<&str> {
    let body = unsafe { name.as_bytes().get_unchecked(..body_len) };
    let (len, _) = lookup_long_fallback(body, w_hi);
    Some(unsafe { name.get_unchecked(body_len - len..body_len) })
}

#[cold]
#[inline(never)]
fn domain_str_long_fallback(name: &str, body_len: usize, w_hi: u64) -> Option<&str> {
    let bytes = name.as_bytes();
    let fqdn = body_len < bytes.len();
    let body = unsafe { bytes.get_unchecked(..body_len) };
    let (len, hint) = lookup_long_fallback(body, w_hi);
    let suffix_len = if fqdn { len + 1 } else { len };
    if suffix_len == 0 || bytes.len() < suffix_len + 2 {
        return None;
    }
    let start = if hint != usize::MAX {
        hint
    } else {
        match rfind_dot(bytes, bytes.len() - suffix_len - 1) {
            Some(dot) => dot + 1,
            None => 0,
        }
    };
    Some(unsafe { name.get_unchecked(start..body_len) })
}

#[cold]
#[inline(never)]
fn is_ps_long_fallback(body: &[u8], w_hi: u64) -> bool {
    lookup_long_fallback(body, w_hi).0 == body.len()
}

enum FastResult {
    Done(usize, usize),
    Special {
        pos_before_d2: usize,
        d2_len: usize,
        tld_len: usize,
        d2_meta: u32,
    },
    LongFallback(u64),
}

/// Unified fast path:
/// - Both `body_len >= 8` and `body_len < 8` use loop-free SWAR dot detection.
/// - All `d2_len <= 12` cases share a single `probe_d2_le12` site (eliminating 4× code duplication).
#[inline(always)]
fn lookup_fast(body: &[u8]) -> FastResult {
    let body_len = body.len();
    let ptr = body.as_ptr();

    let (pos_before_d2, d2_start, d2_len, tld_len, tld_u16, d2_meta) = if body_len >= 8 {
        // SAFETY: `body_len >= 8`.
        let w_hi = unsafe { load_u64_le(ptr, body_len - 8) };
        let x = w_hi ^ 0x2e2e_2e2e_2e2e_2e2e;
        let hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;

        if hz == 0 {
            if body_len <= 16 {
                let rem = body_len - 8;
                if rem == 0 {
                    return FastResult::Done(8, usize::MAX);
                }
                let w_lo = unsafe { load_u64_le(ptr, 0) };
                let x0 = w_lo ^ 0x2e2e_2e2e_2e2e_2e2e;
                let mut hz0 =
                    x0.wrapping_sub(0x0101_0101_0101_0101) & !x0 & 0x8080_8080_8080_8080;
                let shift = (8 - rem) * 8;
                hz0 = (hz0 << shift) >> shift;
                if hz0 == 0 {
                    return FastResult::Done(body_len, usize::MAX);
                }
            }
            return FastResult::LongFallback(w_hi);
        }

        let lz1 = hz.leading_zeros();
        let tld_len = (lz1 >> 3) as usize;
        let hz2 = hz ^ (1u64 << (63 - lz1));
        let tld_u16 = (w_hi >> 48) as u16;

        let (pos_before_d2, d2_start, d2_len, w0, extra) = if hz2 != 0 {
            let lz2 = hz2.leading_zeros();
            let d2_len = (lz2 >> 3) as usize;
            let dot2 = body_len - 1 - d2_len;
            let w0 = (w_hi >> (56 - lz2)) >> 8;
            (dot2, dot2 + 1, d2_len, w0, 0u32)
        } else {
            let base = body_len.saturating_sub(16);
            let rem = (body_len - 8) - base;
            let (pos_before_d2, d2_start) = if rem > 0 {
                // SAFETY: `base + 8 <= body_len`.
                let w_lo = unsafe { load_u64_le(ptr, base) };
                let x0 = w_lo ^ 0x2e2e_2e2e_2e2e_2e2e;
                let mut hz0 =
                    x0.wrapping_sub(0x0101_0101_0101_0101) & !x0 & 0x8080_8080_8080_8080;
                let shift = (8 - rem) * 8;
                hz0 = (hz0 << shift) >> shift;
                if hz0 != 0 {
                    let d = base + 7 - ((hz0.leading_zeros() >> 3) as usize);
                    (d, d + 1)
                } else if base == 0 {
                    (0, 0)
                } else {
                    return FastResult::LongFallback(w_hi);
                }
            } else {
                if tld_len == 7 {
                    return FastResult::Done(7, usize::MAX);
                }
                (0, 0)
            };
            let d2_len = body_len - d2_start;
            // SAFETY: `d2_start + 8 <= body_len`.
            let w0 = unsafe { load_u64_le(ptr, d2_start) };
            if d2_len > 12 {
                let meta = probe_d2_13_16(d2_len, w0, w_hi);
                return finish_d2_probe(pos_before_d2, d2_start, d2_len, tld_len, tld_u16, meta);
            }
            let extra = ((w_hi >> ((15 - d2_len) * 8)) >> 8) as u32;
            (pos_before_d2, d2_start, d2_len, w0, extra)
        };

        let meta = probe_d2_le12(d2_len, w0, extra);
        (pos_before_d2, d2_start, d2_len, tld_len, tld_u16, meta)
    } else {
        // Loop-free SWAR path for `body_len < 8` (`""`, `"com"`, `"co.uk"`, `"www.ck"`, `"a.b.c"`).
        let w = pack_lt8(body);
        let x = w ^ 0x2e2e_2e2e_2e2e_2e2e;
        let hz = x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080;
        if hz == 0 {
            return FastResult::Done(body_len, usize::MAX);
        }
        let lz1 = hz.leading_zeros();
        let dot1 = 7 - ((lz1 >> 3) as usize);
        let tld_len = body_len - 1 - dot1;
        if dot1 == 0 {
            return FastResult::Done(tld_len, usize::MAX);
        }
        let hz2 = hz ^ (1u64 << (63 - lz1));
        let (pos_before_d2, d2_start, w0) = if hz2 != 0 {
            let dot2 = 7 - ((hz2.leading_zeros() >> 3) as usize);
            (dot2, dot2 + 1, (w >> (dot2 * 8)) >> 8)
        } else {
            (0, 0, w)
        };
        let d2_len = body_len - d2_start;
        // Extract trailing 2 bytes directly from `w` (valid when `tld_len == 2` since `body_len >= 3`).
        let tld_u16 = (w >> (body_len.wrapping_sub(2) * 8)) as u16;
        let meta = probe_d2_le12(d2_len, w0, 0);
        (pos_before_d2, d2_start, d2_len, tld_len, tld_u16, meta)
    };

    finish_d2_probe(pos_before_d2, d2_start, d2_len, tld_len, tld_u16, d2_meta)
}

#[inline(always)]
fn finish_d2_probe(
    pos_before_d2: usize,
    d2_start: usize,
    d2_len: usize,
    tld_len: usize,
    tld_u16: u16,
    d2_meta: u32,
) -> FastResult {
    if d2_meta == 0 {
        if tld_len == 2 && is_wildcard_tld2_u16(tld_u16) {
            return FastResult::Done(d2_len, usize::MAX);
        }
        return FastResult::Done(tld_len, d2_start);
    }

    if (d2_meta & D2_FLAG_IS_EXCEPTION) != 0 {
        return FastResult::Done(tld_len, d2_start);
    }

    if (d2_meta & D2_SPECIAL_MASK) == 0 {
        return FastResult::Done(d2_len, usize::MAX);
    }

    FastResult::Special {
        pos_before_d2,
        d2_len,
        tld_len,
        d2_meta,
    }
}

/// Returns `true` if `name` is itself a public suffix (e.g. `com`, `co.uk`, `github.io`).
#[inline]
pub fn is_public_suffix(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes[bytes.len() - 1] == b'.' {
        return false;
    }
    match lookup_fast(bytes) {
        FastResult::Done(len, _) => len == bytes.len(),
        FastResult::Special {
            pos_before_d2,
            d2_len,
            tld_len,
            d2_meta,
        } => finish_special_is_ps(bytes, pos_before_d2, d2_len, tld_len, d2_meta),
        FastResult::LongFallback(w_hi) => is_ps_long_fallback(bytes, w_hi),
    }
}

/// The public suffix of `name`, e.g. `co.uk` for `www.example.co.uk`.
#[inline]
pub fn suffix_str(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let fqdn = bytes.last() == Some(&b'.');
    let body_len = if fqdn { bytes.len() - 1 } else { bytes.len() };
    // SAFETY: `body_len <= bytes.len()`.
    let body = unsafe { bytes.get_unchecked(..body_len) };
    let len = match lookup_fast(body) {
        FastResult::Done(len, _) => len,
        FastResult::Special {
            pos_before_d2,
            d2_len,
            tld_len,
            d2_meta,
        } => {
            return finish_special_suffix(name, body_len, pos_before_d2, d2_len, tld_len, d2_meta);
        }
        FastResult::LongFallback(w_hi) => {
            return suffix_str_long_fallback(name, body_len, w_hi);
        }
    };
    if len == 0 && !fqdn {
        None
    } else {
        let start = body_len - len;
        // SAFETY: `start` and `body_len` are valid UTF-8 boundaries within `name`.
        Some(unsafe { name.get_unchecked(start..body_len) })
    }
}

/// The registrable domain of `name`, e.g. `example.co.uk` for
/// `www.example.co.uk`.
#[inline]
pub fn domain_str(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let fqdn = bytes.last() == Some(&b'.');
    let body_len = if fqdn { bytes.len() - 1 } else { bytes.len() };
    // SAFETY: `body_len <= bytes.len()`.
    let body = unsafe { bytes.get_unchecked(..body_len) };
    let (len, hint) = match lookup_fast(body) {
        FastResult::Done(len, hint) => (len, hint),
        FastResult::Special {
            pos_before_d2,
            d2_len,
            tld_len,
            d2_meta,
        } => {
            return finish_special_domain(name, body_len, pos_before_d2, d2_len, tld_len, d2_meta);
        }
        FastResult::LongFallback(w_hi) => {
            return domain_str_long_fallback(name, body_len, w_hi);
        }
    };
    let suffix_len = if fqdn { len + 1 } else { len };
    if suffix_len == 0 || bytes.len() < suffix_len + 2 {
        return None;
    }
    let start = if hint != usize::MAX {
        hint
    } else {
        match rfind_dot(bytes, bytes.len() - suffix_len - 1) {
            Some(dot) => dot + 1,
            None => 0,
        }
    };
    // SAFETY: `start` and `body_len` are valid UTF-8 boundaries within `name`.
    Some(unsafe { name.get_unchecked(start..body_len) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_cases() {
        assert_eq!(suffix_str("www.example.com"), Some("com"));
        assert_eq!(domain_str("www.example.com"), Some("example.com"));
        assert_eq!(suffix_str("www.example.co.uk"), Some("co.uk"));
        assert_eq!(domain_str("www.example.co.uk"), Some("example.co.uk"));
        assert_eq!(suffix_str("user.github.io"), Some("github.io"));
        assert_eq!(domain_str("user.github.io"), Some("user.github.io"));

        // Wildcard and exception rules
        assert_eq!(suffix_str("ck"), Some("ck"));
        assert_eq!(suffix_str("foo.ck"), Some("foo.ck"));
        assert_eq!(domain_str("bar.foo.ck"), Some("bar.foo.ck"));
        assert_eq!(suffix_str("www.ck"), Some("ck"));
        assert_eq!(domain_str("www.ck"), Some("www.ck"));
        assert_eq!(suffix_str("www.city.kobe.jp"), Some("kobe.jp"));
        assert_eq!(domain_str("www.city.kobe.jp"), Some("city.kobe.jp"));
        assert_eq!(suffix_str("foo.kobe.jp"), Some("foo.kobe.jp"));

        // Unknown TLDs, FQDNs, and edge cases
        assert_eq!(suffix_str("localhost"), Some("localhost"));
        assert_eq!(domain_str("localhost"), None);
        assert_eq!(domain_str("a.localhost"), Some("a.localhost"));
        assert_eq!(suffix_str("www.example.com."), Some("com"));
        assert_eq!(domain_str("www.example.com."), Some("example.com"));
        assert_eq!(suffix_str(""), None);
        assert_eq!(domain_str(""), None);
        assert_eq!(suffix_str("."), Some(""));
        assert_eq!(domain_str("."), None);
        assert_eq!(domain_str("ab."), None);

        // is_public_suffix
        assert!(is_public_suffix("com"));
        assert!(is_public_suffix("co.uk"));
        assert!(is_public_suffix("github.io"));
        assert!(!is_public_suffix("example.com"));
        assert!(!is_public_suffix(""));
        assert!(!is_public_suffix("com."));
    }

    #[test]
    fn exhaustive_matches_reference_trie() {
        use std::collections::HashMap;

        #[derive(Default)]
        struct RefNode {
            is_suffix: bool,
            has_wildcard: bool,
            is_exception: bool,
            children: HashMap<String, RefNode>,
        }

        let rules_text = include_str!("../psl_rules.txt");
        let mut root = RefNode::default();
        let mut rules = Vec::new();
        for line in rules_text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (is_exc, is_wc, dom) = if let Some(r) = line.strip_prefix('!') {
                (true, false, r)
            } else if let Some(r) = line.strip_prefix("*.") {
                (false, true, r)
            } else {
                (false, false, line)
            };
            rules.push((is_exc, is_wc, dom));
            let mut cur = &mut root;
            for label in dom.rsplit('.') {
                cur = cur.children.entry(label.to_string()).or_default();
            }
            if is_exc {
                cur.is_exception = true;
            } else if is_wc {
                cur.has_wildcard = true;
            } else {
                cur.is_suffix = true;
            }
        }

        let ref_suffix_len = |body: &str| -> usize {
            let (mut pos, tld) = match body.rfind('.') {
                Some(dot) => (dot, &body[dot + 1..]),
                None => (0, body),
            };
            let Some(mut node) = root.children.get(tld) else {
                return tld.len();
            };
            let mut cur_len = tld.len();
            let mut best = if node.is_suffix { cur_len } else { 0 };
            while pos > 0 {
                let end = pos;
                let (next_pos, label) = match body[..end].rfind('.') {
                    Some(dot) => (dot, &body[dot + 1..end]),
                    None => (0, &body[..end]),
                };
                if let Some(ch) = node.children.get(label) {
                    if ch.is_exception {
                        best = cur_len;
                        break;
                    }
                    cur_len += 1 + label.len();
                    if ch.is_suffix {
                        best = cur_len;
                    }
                    node = ch;
                    pos = next_pos;
                } else {
                    if node.has_wildcard {
                        best = cur_len + 1 + label.len();
                    }
                    break;
                }
            }
            best
        };

        let check = |name: &str| {
            let fqdn = name.ends_with('.');
            let body = if fqdn { &name[..name.len() - 1] } else { name };
            let len = ref_suffix_len(body);
            let exp_suffix = if len == 0 && !fqdn {
                None
            } else {
                Some(&name[body.len() - len..body.len()])
            };
            let suffix_len = if fqdn { len + 1 } else { len };
            let exp_domain = if suffix_len == 0 || name.len() < suffix_len + 2 {
                None
            } else {
                let sub = &name[..name.len() - suffix_len - 1];
                let start = sub.rfind('.').map_or(0, |d| d + 1);
                Some(&name[start..body.len()])
            };
            let exp_is_ps = !name.is_empty() && !fqdn && len == name.len();

            assert_eq!(suffix_str(name), exp_suffix, "suffix_str({name:?})");
            assert_eq!(domain_str(name), exp_domain, "domain_str({name:?})");
            assert_eq!(
                is_public_suffix(name),
                exp_is_ps,
                "is_public_suffix({name:?})"
            );
        };

        for &(is_exc, is_wc, dom) in &rules {
            check(dom);
            check(&format!("{dom}."));
            check(&format!("sub.{dom}"));
            check(&format!("a.b.{dom}"));
            check(&format!("sub.{dom}."));
            if is_wc {
                check(&format!("wild.{dom}"));
                check(&format!("a.wild.{dom}"));
                check(&format!("verylongwildcardlabel12345.{dom}"));
            }
            if is_exc {
                check(&format!("other.{}", dom.split_once('.').unwrap().1));
            }
        }

        for edge in [
            "",
            ".",
            "..",
            "...",
            "a",
            "a.",
            ".a",
            "ab",
            "ab.",
            ".ab",
            ".com",
            ".ck",
            "a..com",
            "a..ck",
            "foo..",
            "a.b",
            "a.b.c",
            "12345678",
            ".1234567",
            "1.234567",
            "123456.7",
            "a.123456",
            "ab.co.uk",
            "a.co.uk",
            "co.uk.",
            "www.ck.",
            "foo.ck.",
            "a.b.ck",
            "com\0",
            "co.uk\0",
            "a.co.uk\0",
            "www.example.technology",
            "www.foo.xn--4dbrk0ce",
            "sub.xn--j6w193g",
            "www.andøy.no",
            "sub.சிங்கப்பூர்",
            "a.b.verylonglabel01234567890123456789.com",
            "a.b.c.d.e.f.g.h.i.j.k.l.m.n.o.p.q.r.s.t.u.v.w.x.y.z.example.com",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.com",
            "www.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.co.uk",
            "www.salesforce.com",
            "a.b.salesforce.com",
            "a.webaccel.jp",
            "s3.amazonaws.com",
            "a.s3.amazonaws.com",
            "a.s3.us-east-1.amazonaws.com",
            "city.kobe.jp",
            "a.city.kobe.jp",
            "kobe.jp",
            "a.kobe.jp",
            "b.a.kobe.jp",
            "EXAMPLE.COM",
            "WWW.CO.UK",
        ] {
            check(edge);
        }
    }
}
