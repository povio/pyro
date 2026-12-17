//! Public suffix list lookups using a build-time compiled, L1-resident
//! Direct-Depth-2 SIMD-bucketed hash-trie.

include!(concat!(env!("OUT_DIR"), "/psl_table.rs"));

const K1: u64 = 0xa076_1d64_78bd_642f;
const K2: u64 = 0xe703_7ed1_a0b4_28db;
const K3: u64 = 0x8ebc_6af0_9c88_c6e3;

const FLAG_IS_SUFFIX: u8 = 1 << 0;
const FLAG_HAS_WILDCARD: u8 = 1 << 1;
const FLAG_IS_EXCEPTION: u8 = 1 << 2;
const FLAG_HAS_CHILDREN: u8 = 1 << 3;

#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct TagBucket {
    tags: [u8; 14],
    base: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct D2Entry {
    inline: u64,
    off: u16,
    child_idx: u16,
    len: u8,
    flags: u8,
}

impl D2Entry {
    #[inline(always)]
    fn is_suffix(self) -> bool {
        (self.flags & FLAG_IS_SUFFIX) != 0
    }

    #[inline(always)]
    fn has_wildcard(self) -> bool {
        (self.flags & FLAG_HAS_WILDCARD) != 0
    }

    #[inline(always)]
    fn is_exception(self) -> bool {
        (self.flags & FLAG_IS_EXCEPTION) != 0
    }

    #[inline(always)]
    fn has_children(self) -> bool {
        (self.flags & FLAG_HAS_CHILDREN) != 0
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct D2Internal {
    word: u64,
    meta: u32,
    d3_parent_id: u16,
    _pad: u16,
}

impl D2Internal {
    #[inline(always)]
    fn is_single_inline(self) -> bool {
        (self.meta & 1) != 0
    }

    #[inline(always)]
    fn child_is_suffix(self) -> bool {
        (self.meta & (1 << 1)) != 0
    }

    #[inline(always)]
    fn child_has_wildcard(self) -> bool {
        (self.meta & (1 << 2)) != 0
    }

    #[inline(always)]
    fn child_is_exception(self) -> bool {
        (self.meta & (1 << 3)) != 0
    }

    #[inline(always)]
    fn child_has_children(self) -> bool {
        (self.meta & (1 << 4)) != 0
    }

    #[inline(always)]
    fn child_len(self) -> usize {
        ((self.meta >> 8) & 0xFF) as usize
    }

    #[inline(always)]
    fn child_id(self) -> u16 {
        (self.meta >> 16) as u16
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct D3Entry {
    inline: u64,
    parent_id: u16,
    id: u16,
    off: u16,
    len: u8,
    flags: u8,
}

impl D3Entry {
    #[inline(always)]
    fn is_suffix(self) -> bool {
        (self.flags & FLAG_IS_SUFFIX) != 0
    }

    #[inline(always)]
    fn has_wildcard(self) -> bool {
        (self.flags & FLAG_HAS_WILDCARD) != 0
    }

    #[inline(always)]
    fn is_exception(self) -> bool {
        (self.flags & FLAG_IS_EXCEPTION) != 0
    }

    #[inline(always)]
    fn has_children(self) -> bool {
        (self.flags & FLAG_HAS_CHILDREN) != 0
    }
}

#[inline(always)]
fn wymix(a: u64, b: u64) -> u64 {
    let r = (a as u128).wrapping_mul(b as u128);
    (r as u64) ^ ((r >> 64) as u64)
}

#[inline(always)]
fn read_u32_le(b: &[u8], off: usize) -> u32 {
    debug_assert!(off + 4 <= b.len());
    // SAFETY: callers guarantee `off + 4 <= b.len()`.
    unsafe { (b.as_ptr().add(off) as *const u32).read_unaligned().to_le() }
}

#[inline(always)]
fn read_u64_le(b: &[u8], off: usize) -> u64 {
    debug_assert!(off + 8 <= b.len());
    // SAFETY: callers guarantee `off + 8 <= b.len()`.
    unsafe { (b.as_ptr().add(off) as *const u64).read_unaligned().to_le() }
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
fn hash_d2(b: &[u8]) -> (u64, u64) {
    let len = b.len();
    if len <= 16 {
        let d = len - 4;
        let a = (read_u32_le(b, 0) as u64) | ((read_u32_le(b, d.min(4)) as u64) << 32);
        let c = (read_u32_le(b, d.saturating_sub(4)) as u64) | ((read_u32_le(b, d) as u64) << 32);
        let h = wymix(a ^ D2_SEED, c ^ (len as u64).wrapping_mul(K1) ^ K2);
        (h, a)
    } else {
        let a = read_u64_le(b, 0);
        let mut h = wymix(a ^ D2_SEED, (len as u64).wrapping_mul(K1) ^ K2);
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
fn hash_d3(parent_id: u16, b: &[u8]) -> (u64, u64) {
    let len = b.len();
    let p = ((parent_id as u64) << 16) ^ (len as u64);
    if len <= 8 {
        let inline = pack_le8(b);
        let h = wymix(inline ^ D3_SEED, p.wrapping_mul(K1) ^ K2);
        (h, inline)
    } else if len <= 16 {
        let a = read_u64_le(b, 0);
        let c = read_u64_le(b, len - 8);
        let h = wymix(a ^ D3_SEED, c ^ p.wrapping_mul(K1) ^ K2);
        (h, a)
    } else {
        let a = read_u64_le(b, 0);
        let mut h = wymix(a ^ D3_SEED, p.wrapping_mul(K1) ^ K2);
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

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn match_tags(bucket: &TagBucket, tag: u8) -> u16 {
    use core::arch::aarch64::*;
    // SAFETY: `TagBucket` is `#[repr(C, align(16))]` and 16 bytes wide; NEON is mandatory on aarch64.
    unsafe {
        let v = vld1q_u8(bucket.tags.as_ptr());
        let eq = vceqq_u8(v, vdupq_n_u8(tag));
        let bits = vld1q_u8(
            [1u8, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 0, 0].as_ptr(),
        );
        let m = vandq_u8(eq, bits);
        if vmaxvq_u8(m) == 0 {
            return 0;
        }
        let lo = vaddv_u8(vget_low_u8(m)) as u16;
        let hi = vaddv_u8(vget_high_u8(m)) as u16;
        lo | (hi << 8)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn match_tags(bucket: &TagBucket, tag: u8) -> u16 {
    use core::arch::x86_64::*;
    // SAFETY: `TagBucket` is `#[repr(C, align(16))]` and 16 bytes wide; SSE2 is mandatory on x86_64.
    unsafe {
        let v = _mm_load_si128((bucket as *const TagBucket).cast::<__m128i>());
        let eq = _mm_cmpeq_epi8(v, _mm_set1_epi8(tag as i8));
        (_mm_movemask_epi8(eq) as u16) & 0x3FFF
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[inline(always)]
fn match_tags(bucket: &TagBucket, tag: u8) -> u16 {
    let mut mask = 0u16;
    let mut i = 0;
    while i < 14 {
        if bucket.tags[i] == tag {
            mask |= 1u16 << i;
        }
        i += 1;
    }
    mask
}

#[inline(always)]
fn lookup_d2(s2: &[u8]) -> Option<D2Entry> {
    let len = s2.len();
    if len < D2_MIN_LEN || len > D2_MAX_LEN {
        return None;
    }
    let (h, inline) = hash_d2(s2);
    let bucket = &D2_BUCKETS[(h as usize) & D2_BUCKET_MASK];
    let mut mask = match_tags(bucket, tag_from_hash(h));
    if mask == 0 {
        return None;
    }
    let base = bucket.base as usize;
    while mask != 0 {
        let lane = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let e = D2_ENTRIES[base + lane];
        if e.len as usize == len && e.inline == inline {
            if len <= 8
                || &D2_LONG_STRINGS[e.off as usize..e.off as usize + len - 8] == &s2[8..]
            {
                return Some(e);
            }
        }
    }
    None
}

#[inline(always)]
fn lookup_d3_hashed(parent_id: u16, label: &[u8], h: u64, inline: u64) -> Option<D3Entry> {
    let bucket = &D3_BUCKETS[(h as usize) & D3_BUCKET_MASK];
    let mut mask = match_tags(bucket, tag_from_hash(h));
    if mask == 0 {
        return None;
    }
    let base = bucket.base as usize;
    let len = label.len();
    while mask != 0 {
        let lane = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let e = D3_ENTRIES[base + lane];
        if e.parent_id == parent_id && e.len as usize == len && e.inline == inline {
            if len <= 8
                || &D3_LONG_STRINGS[e.off as usize..e.off as usize + len - 8] == &label[8..]
            {
                return Some(e);
            }
        }
    }
    None
}

#[inline(always)]
fn lookup_d3(parent_id: u16, label: &[u8]) -> Option<D3Entry> {
    let (h, inline) = hash_d3(parent_id, label);
    lookup_d3_hashed(parent_id, label, h, inline)
}

#[inline(always)]
fn rfind_dot(haystack: &[u8]) -> Option<usize> {
    const DOT_SPLAT: u64 = 0x2e2e_2e2e_2e2e_2e2e;
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;

    let mut i = haystack.len();
    while i >= 8 {
        i -= 8;
        let w = read_u64_le(haystack, i);
        let x = w ^ DOT_SPLAT;
        let m = x.wrapping_sub(LO) & !x & HI;
        if m != 0 {
            return Some(i + 7 - (m.leading_zeros() as usize >> 3));
        }
    }
    while i > 0 {
        i -= 1;
        if haystack[i] == b'.' {
            return Some(i);
        }
    }
    None
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn dot_mask_16(ptr: *const u8) -> u16 {
    use core::arch::aarch64::*;
    // SAFETY: caller guarantees `ptr` is valid for 16 readable bytes; NEON is mandatory on aarch64.
    unsafe {
        let v = vld1q_u8(ptr);
        let eq = vceqq_u8(v, vdupq_n_u8(b'.'));
        let bits = vld1q_u8(
            [1u8, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128].as_ptr(),
        );
        let m = vandq_u8(eq, bits);
        let lo = vaddv_u8(vget_low_u8(m)) as u16;
        let hi = vaddv_u8(vget_high_u8(m)) as u16;
        lo | (hi << 8)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn dot_mask_16(ptr: *const u8) -> u16 {
    use core::arch::x86_64::*;
    // SAFETY: caller guarantees `ptr` is valid for 16 readable bytes; SSE2 is mandatory on x86_64.
    unsafe {
        let v = _mm_loadu_si128(ptr.cast::<__m128i>());
        let eq = _mm_cmpeq_epi8(v, _mm_set1_epi8(b'.' as i8));
        _mm_movemask_epi8(eq) as u16
    }
}

/// Finds the last dot `dot1` and, if present, the second-to-last dot `dot2`
/// in a single-shot SIMD (16B) / overlapping SWAR (8B) pass.
#[inline(always)]
fn find_last_two_dots(haystack: &[u8]) -> Option<(usize, Option<usize>)> {
    let len = haystack.len();

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    if len >= 16 {
        let mut base = len - 16;
        loop {
            // SAFETY: `base + 16 <= len`.
            let mask = dot_mask_16(unsafe { haystack.as_ptr().add(base) });
            if mask != 0 {
                let lz1 = mask.leading_zeros();
                let dot1 = base + 15 - (lz1 as usize);
                let mask2 = mask ^ (0x8000u16 >> lz1);
                if mask2 != 0 {
                    let dot2 = base + 15 - (mask2.leading_zeros() as usize);
                    return Some((dot1, Some(dot2)));
                }
                return Some((dot1, rfind_dot(&haystack[..base])));
            }
            if base == 0 {
                return None;
            }
            base = base.saturating_sub(16);
        }
    }

    const DOT_SPLAT: u64 = 0x2e2e_2e2e_2e2e_2e2e;
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;

    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    if len >= 16 {
        let mut i = len;
        while i >= 8 {
            i -= 8;
            let w = read_u64_le(haystack, i);
            let x = w ^ DOT_SPLAT;
            let m = x.wrapping_sub(LO) & !x & HI;
            if m != 0 {
                let lz1 = m.leading_zeros();
                let dot1 = i + 7 - (lz1 as usize >> 3);
                let m2 = m & !(1u64 << (63 - lz1));
                if m2 != 0 {
                    let dot2 = i + 7 - (m2.leading_zeros() as usize >> 3);
                    return Some((dot1, Some(dot2)));
                }
                return Some((dot1, rfind_dot(&haystack[..i])));
            }
        }
        return None;
    }

    if len >= 8 {
        let hi_off = len - 8;
        let w_hi = read_u64_le(haystack, hi_off);
        let x_hi = w_hi ^ DOT_SPLAT;
        let m_hi = x_hi.wrapping_sub(LO) & !x_hi & HI;
        if m_hi != 0 {
            let lz1 = m_hi.leading_zeros();
            let dot1 = hi_off + 7 - (lz1 as usize >> 3);
            let m2 = m_hi & !(1u64 << (63 - lz1));
            if m2 != 0 {
                let dot2 = hi_off + 7 - (m2.leading_zeros() as usize >> 3);
                return Some((dot1, Some(dot2)));
            }
            if hi_off == 0 {
                return Some((dot1, None));
            }
            let w_lo = read_u64_le(haystack, 0);
            let x_lo = w_lo ^ DOT_SPLAT;
            let keep_bits = (hi_off * 8) as u32;
            let keep_mask = (1u64 << keep_bits) - 1;
            let m_lo = (x_lo.wrapping_sub(LO) & !x_lo & HI) & keep_mask;
            return if m_lo != 0 {
                Some((dot1, Some(7 - (m_lo.leading_zeros() as usize >> 3))))
            } else {
                Some((dot1, None))
            };
        }
        if hi_off == 0 {
            return None;
        }
        let w_lo = read_u64_le(haystack, 0);
        let x_lo = w_lo ^ DOT_SPLAT;
        let keep_bits = (hi_off * 8) as u32;
        let keep_mask = (1u64 << keep_bits) - 1;
        let m_lo = (x_lo.wrapping_sub(LO) & !x_lo & HI) & keep_mask;
        if m_lo != 0 {
            let lz1 = m_lo.leading_zeros();
            let dot1 = 7 - (lz1 as usize >> 3);
            let m2 = m_lo & !(1u64 << (63 - lz1));
            return if m2 != 0 {
                Some((dot1, Some(7 - (m2.leading_zeros() as usize >> 3))))
            } else {
                Some((dot1, None))
            };
        }
        return None;
    }

    let mut i = len;
    while i > 0 {
        i -= 1;
        if haystack[i] == b'.' {
            let dot1 = i;
            let mut j = i;
            while j > 0 {
                j -= 1;
                if haystack[j] == b'.' {
                    return Some((dot1, Some(j)));
                }
            }
            return Some((dot1, None));
        }
    }
    None
}

/// Continuation into Depth 3+ after a Depth-2 hit with `has_children`.
#[inline(never)]
fn walk_depth3_plus(
    body: &[u8],
    mut pos: usize,
    mut current_len: usize,
    mut best_len: usize,
    d2_has_wildcard: bool,
    child_idx: u16,
) -> (usize, Option<usize>) {
    let internal = D2_INTERNAL[child_idx as usize];
    let end = pos;
    let (next_pos, label_start, label) = match rfind_dot(&body[..end]) {
        Some(dot) => (dot, dot + 1, &body[dot + 1..end]),
        None => (0, 0, &body[..end]),
    };

    let (mut cur_id, mut cur_has_children, mut cur_has_wildcard);

    if internal.is_single_inline() {
        if label.len() == internal.child_len() && pack_le8(label) == internal.word {
            if internal.child_is_exception() {
                return (current_len, Some(label_start));
            }
            current_len += 1 + label.len();
            if internal.child_is_suffix() {
                best_len = current_len;
            }
            cur_id = internal.child_id();
            cur_has_children = internal.child_has_children();
            cur_has_wildcard = internal.child_has_wildcard();
            pos = next_pos;
        } else {
            return if d2_has_wildcard {
                (current_len + 1 + label.len(), None)
            } else if best_len == current_len {
                (best_len, Some(label_start))
            } else {
                (best_len, None)
            };
        }
    } else {
        let pid = internal.d3_parent_id;
        let (h, inline) = hash_d3(pid, label);
        let bloom_hit = (internal.word & bloom_mask_from_hash(h)) == bloom_mask_from_hash(h);
        if bloom_hit {
            if let Some(child) = lookup_d3_hashed(pid, label, h, inline) {
                if child.is_exception() {
                    return (current_len, Some(label_start));
                }
                current_len += 1 + label.len();
                if child.is_suffix() {
                    best_len = current_len;
                }
                cur_id = child.id;
                cur_has_children = child.has_children();
                cur_has_wildcard = child.has_wildcard();
                pos = next_pos;
            } else {
                return if d2_has_wildcard {
                    (current_len + 1 + label.len(), None)
                } else if best_len == current_len {
                    (best_len, Some(label_start))
                } else {
                    (best_len, None)
                };
            }
        } else {
            return if d2_has_wildcard {
                (current_len + 1 + label.len(), None)
            } else if best_len == current_len {
                (best_len, Some(label_start))
            } else {
                (best_len, None)
            };
        }
    }

    let mut domain_start_hint = None;
    while pos > 0 {
        if !cur_has_children {
            if cur_has_wildcard {
                let label_start = match rfind_dot(&body[..pos]) {
                    Some(dot) => dot + 1,
                    None => 0,
                };
                best_len = current_len + 1 + (pos - label_start);
                domain_start_hint = None;
            }
            break;
        }

        let end = pos;
        let (next_pos, label_start, label) = match rfind_dot(&body[..end]) {
            Some(dot) => (dot, dot + 1, &body[dot + 1..end]),
            None => (0, 0, &body[..end]),
        };

        if let Some(child) = lookup_d3(cur_id, label) {
            if child.is_exception() {
                best_len = current_len;
                domain_start_hint = Some(label_start);
                break;
            }
            current_len += 1 + label.len();
            if child.is_suffix() {
                best_len = current_len;
                domain_start_hint = None;
            }
            cur_id = child.id;
            cur_has_children = child.has_children();
            cur_has_wildcard = child.has_wildcard();
            pos = next_pos;
        } else {
            if cur_has_wildcard {
                best_len = current_len + 1 + label.len();
                domain_start_hint = None;
            } else if best_len == current_len {
                domain_start_hint = Some(label_start);
            }
            break;
        }
    }

    (best_len, domain_start_hint)
}

/// Returns `(suffix_len, domain_start_hint)` for `body` (with any trailing `.` stripped).
/// `domain_start_hint` is `Some(idx)` when the registrable root label was already
/// scanned during trie traversal, avoiding a redundant `rfind_dot` in `domain_str`.
#[inline(always)]
fn lookup_suffix_and_domain(body: &[u8]) -> (usize, Option<usize>) {
    let body_len = body.len();
    let Some((dot1, dot2)) = find_last_two_dots(body) else {
        // Single label (or empty): zero hashes, zero table loads.
        return (body_len, None);
    };
    let tld_len = body_len - dot1 - 1;
    if dot1 == 0 {
        // Leading dot (e.g. ".com"): only the TLD label exists.
        return (tld_len, None);
    }

    let (pos, l2_start) = match dot2 {
        Some(d2) => (d2, d2 + 1),
        None => (0, 0),
    };
    let s2 = &body[l2_start..];

    if let Some(d2) = lookup_d2(s2) {
        if d2.is_exception() {
            return (tld_len, Some(l2_start));
        }
        let current_len = s2.len();
        let best_len = if d2.is_suffix() { current_len } else { tld_len };
        if pos == 0 {
            return (best_len, None);
        }
        if !d2.has_children() {
            if d2.has_wildcard() {
                let label_start = match rfind_dot(&body[..pos]) {
                    Some(dot) => dot + 1,
                    None => 0,
                };
                return (current_len + 1 + (pos - label_start), None);
            }
            return (best_len, None);
        }
        return walk_depth3_plus(
            body,
            pos,
            current_len,
            best_len,
            d2.has_wildcard(),
            d2.child_idx,
        );
    }

    // Depth-2 miss (~95% of web traffic): branchless 2-char wildcard TLD check.
    let wc_key = if tld_len == 2 {
        u16::from_le_bytes([body[body_len - 2], body[body_len - 1]])
    } else {
        0
    };
    if is_wildcard_tld2(wc_key) {
        return (s2.len(), None);
    }
    (tld_len, Some(l2_start))
}

/// Returns `true` if `name` is itself a public suffix (e.g. `com`, `co.uk`, `github.io`).
#[inline]
pub fn is_public_suffix(name: &str) -> bool {
    let bytes = name.as_bytes();
    let len = bytes.len();
    if len == 0 || bytes[len - 1] == b'.' {
        return false;
    }
    let Some((dot1, dot2)) = find_last_two_dots(bytes) else {
        // Single-label non-empty host is always a public suffix (implicit `*` rule).
        return true;
    };
    if dot1 == 0 {
        return false;
    }

    let tld_len = len - dot1 - 1;
    let (pos, l2_start) = match dot2 {
        Some(d2) => (d2, d2 + 1),
        None => (0, 0),
    };
    let s2 = &bytes[l2_start..];

    if let Some(d2) = lookup_d2(s2) {
        if d2.is_exception() {
            return false;
        }
        if pos == 0 {
            return l2_start == 0 && d2.is_suffix();
        }
        if !d2.has_children() {
            if d2.has_wildcard() {
                return rfind_dot(&bytes[..pos]).is_none();
            }
            return false;
        }
        let current_len = s2.len();
        let best_len = if d2.is_suffix() { current_len } else { tld_len };
        return walk_depth3_plus(
            bytes,
            pos,
            current_len,
            best_len,
            d2.has_wildcard(),
            d2.child_idx,
        )
        .0 == len;
    }

    // Depth-2 miss: only a 2-label input under a wildcard TLD can be a public suffix.
    let wc_key = if (l2_start == 0) & (tld_len == 2) {
        u16::from_le_bytes([bytes[len - 2], bytes[len - 1]])
    } else {
        0
    };
    is_wildcard_tld2(wc_key)
}

/// The public suffix of `name`, e.g. `co.uk` for `www.example.co.uk`.
#[inline]
pub fn suffix_str(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let fqdn = bytes.last() == Some(&b'.');
    let body = if fqdn {
        &bytes[..bytes.len() - 1]
    } else {
        bytes
    };
    let (len, _) = lookup_suffix_and_domain(body);
    if len == 0 && !fqdn {
        None
    } else {
        Some(&name[body.len() - len..body.len()])
    }
}

/// The registrable domain of `name`, e.g. `example.co.uk` for
/// `www.example.co.uk`.
#[inline]
pub fn domain_str(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let fqdn = bytes.last() == Some(&b'.');
    let body = if fqdn {
        &bytes[..bytes.len() - 1]
    } else {
        bytes
    };
    let (len, domain_start_hint) = lookup_suffix_and_domain(body);
    let suffix_len = if fqdn { len + 1 } else { len };
    if suffix_len == 0 || bytes.len() < suffix_len + 2 {
        return None;
    }
    let start = match domain_start_hint {
        Some(start) => start,
        None => {
            let subdomain = &bytes[..bytes.len() - suffix_len - 1];
            match rfind_dot(subdomain) {
                Some(dot) => dot + 1,
                None => 0,
            }
        }
    };
    Some(&name[start..body.len()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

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

    #[derive(Default)]
    struct RefNode {
        is_suffix: bool,
        has_wildcard: bool,
        is_exception: bool,
        children: BTreeMap<Vec<u8>, RefNode>,
    }

    fn build_ref_trie() -> RefNode {
        let rules_text = include_str!("../psl_rules.txt");
        let mut root = RefNode::default();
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
        root
    }

    fn ref_suffix_len(root: &RefNode, body: &[u8]) -> usize {
        let (mut pos, tld) = match body.iter().rposition(|&b| b == b'.') {
            Some(dot) => (dot, &body[dot + 1..]),
            None => (0, body),
        };
        let Some(mut node) = root.children.get(tld) else {
            return tld.len();
        };
        let mut current_len = tld.len();
        let mut best_len = if node.is_suffix { current_len } else { 0 };
        while pos > 0 {
            if node.children.is_empty() {
                if node.has_wildcard {
                    let label_start = match body[..pos].iter().rposition(|&b| b == b'.') {
                        Some(dot) => dot + 1,
                        None => 0,
                    };
                    best_len = current_len + 1 + (pos - label_start);
                }
                break;
            }
            let end = pos;
            let (next_pos, label) = match body[..end].iter().rposition(|&b| b == b'.') {
                Some(dot) => (dot, &body[dot + 1..end]),
                None => (0, &body[..end]),
            };
            if let Some(child) = node.children.get(label) {
                if child.is_exception {
                    best_len = current_len;
                    break;
                }
                current_len += 1 + label.len();
                if child.is_suffix {
                    best_len = current_len;
                }
                node = child;
                pos = next_pos;
            } else {
                if node.has_wildcard {
                    best_len = current_len + 1 + label.len();
                }
                break;
            }
        }
        best_len
    }

    fn ref_suffix_str<'a>(root: &RefNode, name: &'a str) -> Option<&'a str> {
        let bytes = name.as_bytes();
        let fqdn = bytes.last() == Some(&b'.');
        let body = if fqdn { &bytes[..bytes.len() - 1] } else { bytes };
        let len = ref_suffix_len(root, body);
        if len == 0 && !fqdn {
            None
        } else {
            Some(&name[body.len() - len..body.len()])
        }
    }

    fn ref_domain_str<'a>(root: &RefNode, name: &'a str) -> Option<&'a str> {
        let bytes = name.as_bytes();
        let fqdn = bytes.last() == Some(&b'.');
        let body = if fqdn { &bytes[..bytes.len() - 1] } else { bytes };
        let len = ref_suffix_len(root, body);
        let suffix_len = if fqdn { len + 1 } else { len };
        if suffix_len == 0 || bytes.len() < suffix_len + 2 {
            return None;
        }
        let subdomain = &bytes[..bytes.len() - suffix_len - 1];
        let start = match subdomain.iter().rposition(|&b| b == b'.') {
            Some(dot) => dot + 1,
            None => 0,
        };
        Some(&name[start..body.len()])
    }

    fn ref_is_public_suffix(root: &RefNode, name: &str) -> bool {
        let bytes = name.as_bytes();
        !bytes.is_empty()
            && bytes.last() != Some(&b'.')
            && ref_suffix_len(root, bytes) == bytes.len()
    }

    #[test]
    fn exhaustive_differential_against_reference_trie() {
        let root = build_ref_trie();
        let rules_text = include_str!("../psl_rules.txt");

        let check = |s: &str| {
            assert_eq!(
                suffix_str(s),
                ref_suffix_str(&root, s),
                "suffix_str mismatch for {s:?}"
            );
            assert_eq!(
                domain_str(s),
                ref_domain_str(&root, s),
                "domain_str mismatch for {s:?}"
            );
            assert_eq!(
                is_public_suffix(s),
                ref_is_public_suffix(&root, s),
                "is_public_suffix mismatch for {s:?}"
            );
        };

        // Malformed and edge-case inputs
        for s in [
            "",
            ".",
            "..",
            "...",
            ".com",
            "..com",
            "a..com",
            ".co.uk",
            "a..co.uk",
            ".ck",
            "a..ck",
            "www.ck",
            "sub.www.ck",
            "a.b.www.ck",
            "foo.ck",
            "bar.foo.ck",
            "kobe.jp",
            "foo.kobe.jp",
            "city.kobe.jp",
            "www.city.kobe.jp",
            "webaccel.jp",
            "foo.webaccel.jp",
            "127.0.0.1",
            "localhost",
            "a.b",
            "a.b.",
            "ab.",
            "a.",
            "example.com.",
            "www.example.co.uk.",
        ] {
            check(s);
        }

        // Every single one of the 10,803 rules in multiple forms
        for line in rules_text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let dom = line
                .strip_prefix('!')
                .or_else(|| line.strip_prefix("*."))
                .unwrap_or(line);

            check(dom);
            check(&format!("{dom}."));
            check(&format!("foo.{dom}"));
            check(&format!("bar.foo.{dom}"));
            check(&format!("a.b.c.{dom}"));
            check(&format!(".{dom}"));
            check(&format!("x..{dom}"));
        }
    }
}
