//! Public suffix list lookups using a compact, build-time compiled hash-trie.

include!(concat!(env!("OUT_DIR"), "/psl_table.rs"));

const TABLE_MASK: usize = 32768 - 1;
const ROOT_PARENT: u16 = u16::MAX - 1;

#[repr(C)]
#[derive(Copy, Clone)]
struct Entry {
    inline_label: u64,
    // bits 0..20: label_off
    // bits 20..26: label_len
    // bit 26: is_suffix
    // bit 27: has_wildcard
    // bit 28: is_exception
    // bit 29: has_children
    label_and_flags: u32,
    parent: u16,
    id: u16,
}

impl Entry {
    #[inline(always)]
    fn label_off(self) -> usize {
        (self.label_and_flags & 0xFFFFF) as usize
    }

    #[inline(always)]
    fn label_len(self) -> usize {
        ((self.label_and_flags >> 20) & 0x3F) as usize
    }

    #[inline(always)]
    fn label(self) -> &'static [u8] {
        let off = self.label_off();
        let len = self.label_len();
        &LABELS[off..off + len]
    }

    #[inline(always)]
    fn matches_inline(self, parent: u16, len: usize, inline: u64) -> bool {
        self.parent == parent && self.label_len() == len && self.inline_label == inline
    }

    #[inline(always)]
    fn matches_long(self, parent: u16, label: &[u8]) -> bool {
        self.parent == parent && self.label_len() == label.len() && self.label() == label
    }

    #[inline(always)]
    fn is_suffix(self) -> bool {
        (self.label_and_flags & (1 << 26)) != 0
    }

    #[inline(always)]
    fn has_wildcard(self) -> bool {
        (self.label_and_flags & (1 << 27)) != 0
    }

    #[inline(always)]
    fn is_exception(self) -> bool {
        (self.label_and_flags & (1 << 28)) != 0
    }

    #[inline(always)]
    fn has_children(self) -> bool {
        (self.label_and_flags & (1 << 29)) != 0
    }
}

#[inline(always)]
fn pack_inline_label(b: &[u8]) -> u64 {
    let len = b.len();
    if len == 8 {
        u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    } else if len >= 4 {
        let lo = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64;
        let hi = u32::from_le_bytes([b[len - 4], b[len - 3], b[len - 2], b[len - 1]]) as u64;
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
fn hash_inline_64(parent: u16, len: usize, inline: u64) -> u64 {
    let mut h = (parent as u64).wrapping_mul(0x517c_c1b7_2722_0a95) ^ (len as u64);
    h = (h.rotate_left(5) ^ inline).wrapping_mul(0x517c_c1b7_2722_0a95);
    h = (h ^ (h >> 32)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^ (h >> 31)
}

#[inline(always)]
fn hash_long_64(parent: u16, b: &[u8]) -> u64 {
    let len = b.len();
    let mut h = (parent as u64).wrapping_mul(0x517c_c1b7_2722_0a95) ^ (len as u64);
    let mut i = 0;
    while i + 8 <= len {
        let w = u64::from_le_bytes([
            b[i],
            b[i + 1],
            b[i + 2],
            b[i + 3],
            b[i + 4],
            b[i + 5],
            b[i + 6],
            b[i + 7],
        ]);
        h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        i += 8;
    }
    if i < len {
        let tail = u64::from_le_bytes([
            b[len - 8],
            b[len - 7],
            b[len - 6],
            b[len - 5],
            b[len - 4],
            b[len - 3],
            b[len - 2],
            b[len - 1],
        ]);
        h = (h.rotate_left(5) ^ tail).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    h = (h ^ (h >> 32)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^ (h >> 31)
}

#[inline(always)]
fn lookup_edge(parent: u16, label: &[u8]) -> Option<Entry> {
    let len = label.len();
    if len <= 8 {
        let inline = pack_inline_label(label);
        let h = hash_inline_64(parent, len, inline);
        let s1 = (h as usize) & TABLE_MASK;
        let e1 = TABLE[s1];
        if e1.parent == u16::MAX {
            return None;
        }
        if e1.matches_inline(parent, len, inline) {
            return Some(e1);
        }
        let s2 = ((h >> 16) as usize) & TABLE_MASK;
        let e2 = TABLE[s2];
        if e2.matches_inline(parent, len, inline) {
            return Some(e2);
        }
        None
    } else {
        let h = hash_long_64(parent, label);
        let s1 = (h as usize) & TABLE_MASK;
        let e1 = TABLE[s1];
        if e1.parent == u16::MAX {
            return None;
        }
        if e1.matches_long(parent, label) {
            return Some(e1);
        }
        let s2 = ((h >> 16) as usize) & TABLE_MASK;
        let e2 = TABLE[s2];
        if e2.matches_long(parent, label) {
            return Some(e2);
        }
        None
    }
}

#[inline(always)]
fn rfind_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    let mut i = haystack.len();
    while i > 0 {
        i -= 1;
        if haystack[i] == needle {
            return Some(i);
        }
    }
    None
}

/// Returns `(suffix_len, domain_start_hint)` for `body` (with any trailing `.` stripped).
/// `domain_start_hint` is `Some(idx)` when the registrable root label was already
/// scanned during trie traversal, avoiding a redundant `rfind_byte` in `domain_str`.
#[inline(always)]
fn lookup_suffix_and_domain(body: &[u8]) -> (usize, Option<usize>) {
    let (mut pos, tld) = match rfind_byte(body, b'.') {
        Some(dot) => (dot, &body[dot + 1..]),
        None => (0, body),
    };

    let mut node = if tld.len() == 2 {
        let c0 = tld[0].wrapping_sub(b'a');
        let c1 = tld[1].wrapping_sub(b'a');
        if c0 < 26 && c1 < 26 {
            let e = TLD2[(c0 as usize) * 26 + (c1 as usize)];
            if e.parent == u16::MAX {
                return (2, None);
            }
            e
        } else {
            let Some(e) = lookup_edge(ROOT_PARENT, tld) else {
                return (tld.len(), None);
            };
            e
        }
    } else {
        let Some(e) = lookup_edge(ROOT_PARENT, tld) else {
            return (tld.len(), None);
        };
        e
    };

    let mut current_len = tld.len();
    let mut best_len = if node.is_suffix() { current_len } else { 0 };
    let mut domain_start_hint = None;

    while pos > 0 {
        if !node.has_children() {
            if node.has_wildcard() {
                let label_start = match rfind_byte(&body[..pos], b'.') {
                    Some(dot) => dot + 1,
                    None => 0,
                };
                best_len = current_len + 1 + (pos - label_start);
                domain_start_hint = None;
            }
            break;
        }

        let end = pos;
        let (next_pos, label_start, label) = match rfind_byte(&body[..end], b'.') {
            Some(dot) => (dot, dot + 1, &body[dot + 1..end]),
            None => (0, 0, &body[..end]),
        };

        if let Some(child) = lookup_edge(node.id, label) {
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
            node = child;
            pos = next_pos;
        } else {
            if node.has_wildcard() {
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

/// Returns `true` if `name` is itself a public suffix (e.g. `com`, `co.uk`, `github.io`).
#[inline]
pub fn is_public_suffix(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.last() != Some(&b'.')
        && lookup_suffix_and_domain(bytes).0 == bytes.len()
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
            match rfind_byte(subdomain, b'.') {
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
}
