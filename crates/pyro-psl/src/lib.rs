//! Public suffix list lookups using a compact, build-time compiled hash-trie.

include!(concat!(env!("OUT_DIR"), "/psl_table.rs"));

const TABLE_MASK: usize = 32768 - 1;
const ROOT_PARENT: u16 = u16::MAX - 1;

#[repr(C)]
#[derive(Copy, Clone)]
struct Entry {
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
fn hash_edge(parent: u16, b: &[u8]) -> usize {
    let mut h = (parent as u32).wrapping_mul(0x9e37_79b9) ^ (b.len() as u32);
    for &byte in b {
        h = (h.rotate_left(5) ^ (byte as u32)).wrapping_mul(0x9e37_79b9);
    }
    (h as usize) & TABLE_MASK
}

#[inline(always)]
fn lookup_edge(parent: u16, label: &[u8]) -> Option<Entry> {
    let mut slot = hash_edge(parent, label);
    loop {
        let entry = TABLE[slot];
        if entry.parent == u16::MAX {
            return None;
        }
        if entry.parent == parent && entry.label_len() == label.len() && entry.label() == label {
            return Some(entry);
        }
        slot = (slot + 1) & TABLE_MASK;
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

#[inline(always)]
fn lookup_suffix_len(body: &[u8]) -> usize {
    let (mut pos, tld) = match rfind_byte(body, b'.') {
        Some(dot) => (dot, &body[dot + 1..]),
        None => (0, body),
    };

    let Some(mut node) = lookup_edge(ROOT_PARENT, tld) else {
        return tld.len();
    };

    let mut current_len = tld.len();
    let mut best_len = if node.is_suffix() { current_len } else { 0 };

    while pos > 0 {
        if !node.has_children() {
            if node.has_wildcard() {
                let label_start = match rfind_byte(&body[..pos], b'.') {
                    Some(dot) => dot + 1,
                    None => 0,
                };
                best_len = current_len + 1 + (pos - label_start);
            }
            break;
        }

        let end = pos;
        let (next_pos, label) = match rfind_byte(&body[..end], b'.') {
            Some(dot) => (dot, &body[dot + 1..end]),
            None => (0, &body[..end]),
        };

        if let Some(child) = lookup_edge(node.id, label) {
            if child.is_exception() {
                best_len = current_len;
                break;
            }
            current_len += 1 + label.len();
            if child.is_suffix() {
                best_len = current_len;
            }
            node = child;
            pos = next_pos;
        } else {
            if node.has_wildcard() {
                best_len = current_len + 1 + label.len();
            }
            break;
        }
    }

    best_len
}

/// Returns `true` if `name` is itself a public suffix (e.g. `com`, `co.uk`, `github.io`).
#[inline]
pub fn is_public_suffix(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty() && bytes.last() != Some(&b'.') && lookup_suffix_len(bytes) == bytes.len()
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
    let len = lookup_suffix_len(body);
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
    let len = lookup_suffix_len(body);
    let suffix_len = if fqdn { len + 1 } else { len };
    if suffix_len == 0 || bytes.len() < suffix_len + 2 {
        return None;
    }
    let subdomain = &bytes[..bytes.len() - suffix_len - 1];
    let start = match rfind_byte(subdomain, b'.') {
        Some(dot) => dot + 1,
        None => 0,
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

        // is_public_suffix
        assert!(is_public_suffix("com"));
        assert!(is_public_suffix("co.uk"));
        assert!(is_public_suffix("github.io"));
        assert!(!is_public_suffix("example.com"));
        assert!(!is_public_suffix(""));
        assert!(!is_public_suffix("com."));
    }
}
