//! Owned JavaScriptCore strings and UTF-8 conversion.

use pyro_jsc_sys as sys;
use std::cell::RefCell;
use std::mem::MaybeUninit;

/// An owned, retained `JSStringRef`. Not tied to a context: JSC strings are
/// immutable and usable from any context of the thread that created them.
pub struct JsString(sys::JSStringRef);

impl JsString {
    /// Copies `s` into a new JSC string.
    pub fn new(s: &str) -> JsString {
        // Patched JSC takes Latin-1 with a length: an ASCII string (most
        // names, and script sources) is copied once, with no NUL-terminated
        // copy, scan or decoding first, and text that fits Latin-1 stays
        // 8-bit instead of being widened.
        if let Some(d) = sys::spi::direct_strings() {
            return with_host_units(s, |units| match units {
                // SAFETY: pointer/len describe a live slice; JSC copies it.
                HostUnits::Latin1(b) => JsString(unsafe { (d.create_latin1)(b.as_ptr(), b.len()) }),
                HostUnits::Utf16(u) => Self::from_utf16(u),
            });
        }
        // NUL-free strings go through the UTF-8 C-string entry point: short ones
        // from a stack buffer, ASCII ones of any length from a heap copy. JSC
        // keeps an all-ASCII UTF-8 string as 8-bit characters, half the memory
        // of the UTF-16 form and faster to lex, which matters for script
        // sources (a bundle is megabytes). Everything else is transcoded to
        // UTF-16 once.
        const STACK: usize = 128;
        let bytes = s.as_bytes();
        if !bytes.contains(&0) {
            if s.len() < STACK {
                let mut buf = [MaybeUninit::<u8>::uninit(); STACK];
                // SAFETY: `s.len() < STACK`, writing bytes + NUL terminator.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.as_mut_ptr().cast::<u8>(), bytes.len());
                    buf[bytes.len()].write(0);
                    return JsString(sys::JSStringCreateWithUTF8CString(buf.as_ptr().cast()));
                }
            }
            if bytes.is_ascii() {
                let mut buf = Vec::with_capacity(s.len() + 1);
                buf.extend_from_slice(bytes);
                buf.push(0);
                // SAFETY: buf is NUL-terminated and valid UTF-8.
                return JsString(unsafe { sys::JSStringCreateWithUTF8CString(buf.as_ptr().cast()) });
            }
        }
        Self::from_utf16(&utf16_units(s))
    }

    pub fn from_utf16(chars: &[u16]) -> JsString {
        // SAFETY: pointer/len describe a live slice; JSC copies it.
        JsString(unsafe { sys::JSStringCreateWithCharacters(chars.as_ptr(), chars.len()) })
    }

    /// Takes ownership of a +1 retained string returned by JSC.
    ///
    /// # Safety
    /// `raw` must be a non-null string whose reference the caller owns.
    pub unsafe fn from_raw_owned(raw: sys::JSStringRef) -> JsString {
        debug_assert!(!raw.is_null());
        JsString(raw)
    }

    /// Retains a borrowed string (e.g. a property name passed to a callback).
    ///
    /// # Safety
    /// `raw` must be a live, non-null string.
    pub unsafe fn from_raw_borrowed(raw: sys::JSStringRef) -> JsString {
        JsString(unsafe { sys::JSStringRetain(raw) })
    }

    pub fn as_raw(&self) -> sys::JSStringRef {
        self.0
    }

    pub fn utf16(&self) -> &[u16] {
        // SAFETY: the characters pointer is valid while self holds a retain.
        unsafe { utf16_of(self.0) }
    }

    pub fn len_utf16(&self) -> usize {
        // SAFETY: live string.
        unsafe { sys::JSStringGetLength(self.0) }
    }

    pub fn eq_str(&self, s: &str) -> bool {
        // SAFETY: self holds a retain.
        match unsafe { stored_units(self.0) } {
            Some(crate::StringUnits::Latin1(b)) => eq_latin1_str(b, s),
            Some(crate::StringUnits::Utf16(u)) => eq_utf16_str(u, s),
            None => eq_utf16_str(self.utf16(), s),
        }
    }
}

impl std::fmt::Display for JsString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SAFETY: self holds a retain.
        f.write_str(&unsafe { to_rust_string(self.0) })
    }
}

impl std::fmt::Debug for JsString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.to_string())
    }
}

impl Clone for JsString {
    fn clone(&self) -> Self {
        // SAFETY: live string.
        JsString(unsafe { sys::JSStringRetain(self.0) })
    }
}

impl Drop for JsString {
    fn drop(&mut self) {
        // SAFETY: we own one retain.
        unsafe { sys::JSStringRelease(self.0) }
    }
}

/// A host string's characters in a form JavaScriptCore stores ([`with_host_units`]).
#[derive(Clone, Copy)]
pub(crate) enum HostUnits<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

/// Stack space for transcoding a short non-ASCII string (bytes; half as many
/// UTF-16 units).
const TRANSCODE_STACK: usize = 256;

/// Runs `f` with `s` as JavaScriptCore keeps text: 8-bit (Latin-1) when every
/// scalar fits, as JSC keeps parsed source and JSON, else UTF-16. An ASCII
/// string is passed as it is; other text is transcoded once, on the stack
/// when short.
#[inline]
pub(crate) fn with_host_units<R>(s: &str, f: impl FnOnce(HostUnits<'_>) -> R) -> R {
    if s.is_ascii() {
        return f(HostUnits::Latin1(s.as_bytes()));
    }
    with_transcoded_units(s, f)
}

#[inline(never)]
fn with_transcoded_units<R>(s: &str, f: impl FnOnce(HostUnits<'_>) -> R) -> R {
    let bytes = s.as_bytes();
    // UTF-8 writes U+0080..U+00FF with lead byte 0xC2 or 0xC3 (continuation
    // bytes are 0x80..0xBF, and 0xC0/0xC1 never occur): any byte from 0xC4 up
    // starts a scalar beyond Latin-1.
    if bytes.iter().all(|&b| b < 0xC4) {
        // One Latin-1 byte per scalar: every byte but the continuation bytes.
        let len = bytes.len() - bytes.iter().filter(|&&b| b & 0xC0 == 0x80).count();
        let latin1 = s.chars().map(|c| c as u32 as u8);
        if len <= TRANSCODE_STACK {
            let mut buf = [MaybeUninit::<u8>::uninit(); TRANSCODE_STACK];
            let n = fill(&mut buf, latin1);
            debug_assert_eq!(n, len);
            // SAFETY: the first `n` bytes were written.
            return f(HostUnits::Latin1(unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), n) }));
        }
        let mut v = Vec::with_capacity(len);
        v.extend(latin1);
        return f(HostUnits::Latin1(&v));
    }
    let len = utf16_len(s);
    if len <= TRANSCODE_STACK / 2 {
        let mut buf = [MaybeUninit::<u16>::uninit(); TRANSCODE_STACK / 2];
        let n = fill(&mut buf, s.encode_utf16());
        debug_assert_eq!(n, len);
        // SAFETY: the first `n` units were written.
        return f(HostUnits::Utf16(unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), n) }));
    }
    f(HostUnits::Utf16(&utf16_units(s)))
}

/// Writes `items` to the front of `buf` (as many as fit) and returns how many.
fn fill<T>(buf: &mut [MaybeUninit<T>], items: impl Iterator<Item = T>) -> usize {
    let mut n = 0;
    for (slot, item) in buf.iter_mut().zip(items) {
        slot.write(item);
        n += 1;
    }
    n
}

/// A Latin-1 string as UTF-8: an ASCII one copied as it is.
pub(crate) fn latin1_to_string(b: &[u8]) -> String {
    if b.is_ascii() {
        // SAFETY: ASCII is UTF-8.
        return unsafe { std::str::from_utf8_unchecked(b) }.to_owned();
    }
    let mut out = String::with_capacity(b.len() + b.iter().filter(|&&c| c >= 0x80).count());
    out.extend(b.iter().map(|&c| char::from(c)));
    out
}

/// UTF-16 as UTF-8, unpaired surrogates as U+FFFD; the buffer is sized for
/// the common case (one byte per unit) up front.
///
/// Text that is mostly ASCII (a page of markup with a few names in it: one `Č` makes the whole
/// string 16-bit) is narrowed a block at a time; only the blocks holding something else are
/// decoded unit by unit.
pub(crate) fn utf16_to_string(u: &[u16]) -> String {
    // Fast path for short all-ASCII strings (below `BLOCK`): avoids
    // `char::decode_utf16` iterator overhead on identifiers/text like "p123".
    if u.len() < BLOCK && u.iter().all(|&unit| unit < 0x80) {
        let mut bytes = Vec::with_capacity(u.len());
        bytes.extend(u.iter().map(|&unit| unit as u8));
        // SAFETY: every unit is < 0x80 (ASCII, valid UTF-8).
        return unsafe { String::from_utf8_unchecked(bytes) };
    }
    let mut out = String::with_capacity(u.len());
    let mut rest = u;
    while !rest.is_empty() {
        let blocks = rest.chunks_exact(BLOCK).take_while(|block| block.iter().fold(0, |all, &unit| all | unit) < 0x80).count();
        let (ascii, tail) = rest.split_at(blocks * BLOCK);
        // SAFETY: every unit is below 0x80: ASCII, which is UTF-8.
        unsafe { out.as_mut_vec() }.extend(ascii.iter().map(|&unit| unit as u8));
        // The block that is not ASCII, and the low surrogate of a pair it ends in the middle of.
        let mut end = tail.len().min(BLOCK);
        if end < tail.len() && end > 0 && (0xD800..0xDC00).contains(&tail[end - 1]) {
            end += 1;
        }
        let (other, tail) = tail.split_at(end);
        out.extend(char::decode_utf16(other.iter().copied()).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
        rest = tail;
    }
    out
}

/// Decodes `s` into a stack buffer when it is short ASCII (<= 256 bytes),
/// releases `s` immediately, and invokes `f` with the `&str` slice without
/// any heap allocation. Falls back to `to_rust_string` for longer or non-ASCII
/// strings.
///
/// # Safety
/// `s` must be an owned +1 retained `JSStringRef`; this function releases it.
#[inline]
pub(crate) unsafe fn with_js_string_owned<R>(s: sys::JSStringRef, f: impl FnOnce(&str) -> R) -> R {
    const STACK: usize = 256;
    if let Some(units) = unsafe { stored_units(s) } {
        match units {
            crate::StringUnits::Latin1(b) if b.is_ascii() => {
                // SAFETY: `b` is live while `s` is retained, and ASCII is UTF-8.
                let text = unsafe { std::str::from_utf8_unchecked(b) };
                let r = f(text);
                unsafe { sys::JSStringRelease(s) };
                return r;
            }
            units => {
                let owned = units.to_string_lossy();
                unsafe { sys::JSStringRelease(s) };
                return f(&owned);
            }
        }
    }
    let u = unsafe { utf16_of(s) };
    if u.len() <= STACK {
        let mut buf = [MaybeUninit::<u8>::uninit(); STACK];
        let mut all_ascii = true;
        for (i, &unit) in u.iter().enumerate() {
            if unit >= 0x80 {
                all_ascii = false;
                break;
            }
            buf[i].write(unit as u8);
        }
        if all_ascii {
            let len = u.len();
            unsafe { sys::JSStringRelease(s) };
            // SAFETY: `buf[..len]` was initialized with ASCII bytes (< 0x80).
            let slice = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len) };
            let text = unsafe { std::str::from_utf8_unchecked(slice) };
            return f(text);
        }
    }
    let owned = unsafe { to_rust_string(s) };
    unsafe { sys::JSStringRelease(s) };
    f(&owned)
}

/// The units or bytes checked and converted together ([`utf16_to_string`], [`utf16_units`]).
const BLOCK: usize = 32;

/// The characters `s` stores (patched JSC), or `None` without the entry point.
///
/// # Safety
/// `s` must be live for the returned lifetime.
pub(crate) unsafe fn stored_units<'a>(s: sys::JSStringRef) -> Option<crate::StringUnits<'a>> {
    let d = sys::spi::direct_strings()?;
    let (mut len, mut is_8bit) = (0usize, false);
    // SAFETY: a live string; the characters are its own, valid while it is.
    let p = unsafe { (d.stored_characters)(s, &mut len, &mut is_8bit) };
    Some(if len == 0 {
        crate::StringUnits::Latin1(&[])
    } else if is_8bit {
        crate::StringUnits::Latin1(unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) })
    } else {
        crate::StringUnits::Utf16(unsafe { std::slice::from_raw_parts(p.cast::<u16>(), len) })
    })
}

/// UTF-16 code units of `s` in one allocation of exactly the needed size;
/// `collect()` regrows the buffer for large strings (see
/// `tests/string_allocation.rs`).
pub(crate) fn utf16_units(s: &str) -> Vec<u16> {
    let len = utf16_len(s);
    let mut units = Vec::with_capacity(len);
    // ASCII blocks are widened as they are; a block holding something else is encoded
    // character by character (as [`utf16_to_string`] decodes).
    let mut rest = s;
    while !rest.is_empty() {
        let bytes = rest.as_bytes();
        let blocks = bytes.chunks_exact(BLOCK).take_while(|block| block.iter().fold(0, |all, &b| all | b) < 0x80).count();
        units.extend(bytes[..blocks * BLOCK].iter().map(|&b| u16::from(b)));
        let mut end = (blocks * BLOCK + BLOCK).min(rest.len());
        while !rest.is_char_boundary(end) {
            end += 1;
        }
        units.extend(rest[blocks * BLOCK..end].encode_utf16());
        rest = &rest[end..];
    }
    debug_assert_eq!(units.len(), len);
    units
}

/// Number of UTF-16 code units in `s`: one per scalar value (every byte that
/// is not a UTF-8 continuation byte `10xxxxxx`), plus one more for each 4-byte
/// scalar (lead byte `11110xxx`), which needs a surrogate pair.
pub(crate) fn utf16_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    if bytes.is_ascii() {
        return bytes.len();
    }
    // A byte adds at most 2, so a 127-byte chunk's count fits in a `u8`; the
    // narrow accumulator lets the compiler vectorize the scan.
    bytes
        .chunks(127)
        .map(|chunk| {
            let n = chunk.iter().fold(0u8, |n, &b| n + u8::from(b & 0xC0 != 0x80) + u8::from(b >= 0xF0));
            usize::from(n)
        })
        .sum()
}

/// # Safety
/// `s` must be live for the returned lifetime.
pub(crate) unsafe fn utf16_of<'a>(s: sys::JSStringRef) -> &'a [u16] {
    unsafe {
        let len = sys::JSStringGetLength(s);
        if len == 0 {
            return &[];
        }
        std::slice::from_raw_parts(sys::JSStringGetCharactersPtr(s), len)
    }
}

/// Converts a borrowed JSC string to UTF-8 (lone surrogates become U+FFFD).
///
/// # Safety
/// `s` must be a live string.
pub(crate) unsafe fn to_rust_string(s: sys::JSStringRef) -> String {
    // The stored characters, not `utf16_of`: that widens an 8-bit string
    // (most JSON and names) into a second copy the string keeps.
    match unsafe { stored_units(s) } {
        Some(units) => units.to_string_lossy(),
        None => utf16_to_string(unsafe { utf16_of(s) }),
    }
}

/// Calls `f` with a `&str` decoded from `units` without heap allocation for
/// short ASCII strings (<= 128 code units).
#[inline]
pub(crate) fn with_utf16_str<R>(units: &[u16], f: impl FnOnce(&str) -> R) -> R {
    const STACK: usize = 128;
    if units.len() <= STACK {
        let mut buf = [MaybeUninit::<u8>::uninit(); STACK];
        let mut all_ascii = true;
        for (i, &u) in units.iter().enumerate() {
            if u >= 0x80 {
                all_ascii = false;
                break;
            }
            buf[i].write(u as u8);
        }
        if all_ascii {
            // SAFETY: `buf[..units.len()]` was initialized with ASCII bytes (< 0x80).
            let s = unsafe {
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), units.len()))
            };
            return f(s);
        }
    }
    let owned = utf16_to_string(units);
    f(&owned)
}

/// Calls `f` with a `&str` decoded from a borrowed `JSStringRef` without heap
/// allocation for ASCII strings (zero-copy for 8-bit strings on patched JSC,
/// 128-byte stack buffer for short ASCII on system JSC).
///
/// # Safety
/// `s` must be live for the duration of this call.
#[inline]
pub(crate) unsafe fn with_js_string_str<R>(s: sys::JSStringRef, f: impl FnOnce(&str) -> R) -> R {
    if let Some(units) = unsafe { stored_units(s) } {
        return match units {
            crate::StringUnits::Latin1(b) if b.is_ascii() => {
                // SAFETY: `b` is live while `s` is live, and ASCII is UTF-8.
                f(unsafe { std::str::from_utf8_unchecked(b) })
            }
            crate::StringUnits::Latin1(b) => f(&latin1_to_string(b)),
            crate::StringUnits::Utf16(u) => with_utf16_str(u, f),
        };
    }
    with_utf16_str(unsafe { utf16_of(s) }, f)
}

pub(crate) fn eq_latin1_str(a: &[u8], b: &str) -> bool {
    if b.is_ascii() {
        return a == b.as_bytes();
    }
    a.iter().map(|&c| char::from(c)).eq(b.chars())
}

pub(crate) fn eq_utf16_str(a: &[u16], b: &str) -> bool {
    // Fast path for ASCII: compare unit by byte.
    if b.is_ascii() {
        return a.len() == b.len() && a.iter().zip(b.bytes()).all(|(x, y)| *x == y as u16);
    }
    a.iter().copied().eq(b.encode_utf16())
}

/// Maximum byte length of a dynamic property key cached by [`with_prop_key`].
const PROP_KEY_CACHE_MAX_LEN: usize = 64;
/// Number of direct-mapped slots in the per-thread property key cache (power of two).
const PROP_KEY_CACHE_SLOTS: usize = 256;

struct PropKeyEntry {
    len: u8,
    bytes: [u8; PROP_KEY_CACHE_MAX_LEN],
    js: Option<JsString>,
}

impl PropKeyEntry {
    const EMPTY: Self = Self { len: 0, bytes: [0; PROP_KEY_CACHE_MAX_LEN], js: None };
}

thread_local! {
    /// One JSC string per static name, keyed by the name's address and
    /// length: no hashing of the characters, and literals are deduplicated
    /// by the linker, so a name used at many sites is usually one entry (a
    /// duplicate is merely a second entry with equal contents). Entries are
    /// never removed, so a raw `JSStringRef` taken from the table stays valid
    /// for the thread's lifetime.
    static ATOMS: RefCell<rustc_hash::FxHashMap<(usize, usize), JsString>> =
        RefCell::new(rustc_hash::FxHashMap::default());

    /// Small direct-mapped cache of short property keys for `Object::get`/`set`/`has`/`delete(&str)`.
    /// Avoids allocating, atomizing, and releasing a fresh `JSStringRef` on repeated
    /// string-literal or dynamic property lookups.
    static PROP_KEYS: RefCell<Box<[PropKeyEntry; PROP_KEY_CACHE_SLOTS]>> =
        RefCell::new(Box::new([const { PropKeyEntry::EMPTY }; PROP_KEY_CACHE_SLOTS]));
}

#[inline]
fn prop_key_slot(bytes: &[u8]) -> usize {
    use std::hash::Hasher;
    let mut h = rustc_hash::FxHasher::default();
    h.write(bytes);
    (h.finish() as usize) & (PROP_KEY_CACHE_SLOTS - 1)
}

/// Runs `f` with a `JSStringRef` for `name`, using the per-thread direct-mapped
/// property-key cache for short names (`<= 64` bytes). The `RefCell` borrow is
/// released before `f` runs so re-entrant JS callbacks can safely use the cache,
/// and the cached `JsString` is retained across `f` (atomic refcount bump vs
/// malloc+copy+release) so re-entrant slot eviction remains sound.
#[inline]
pub(crate) fn with_prop_key<R>(name: &str, f: impl FnOnce(sys::JSStringRef) -> R) -> R {
    let bytes = name.as_bytes();
    if bytes.len() <= PROP_KEY_CACHE_MAX_LEN {
        let slot = prop_key_slot(bytes);
        let retained = PROP_KEYS.with(|cache| {
            let mut cache = cache.borrow_mut();
            let entry = &mut cache[slot];
            if let Some(js) = &entry.js {
                if entry.len as usize == bytes.len() && &entry.bytes[..bytes.len()] == bytes {
                    return js.clone();
                }
            }
            let js = JsString::new(name);
            entry.len = bytes.len() as u8;
            entry.bytes[..bytes.len()].copy_from_slice(bytes);
            let out = js.clone();
            entry.js = Some(js);
            out
        });
        return f(retained.as_raw());
    }
    let js = JsString::new(name);
    f(js.as_raw())
}

/// The thread's JSC string for the static name `name`, made on first use:
/// constant property keys ([`crate::Scope::get_hidden`],
/// [`crate::Object::get_atom`]) need no string creation and release per
/// access. The reference is borrowed from the thread's table, which keeps it
/// for the thread's lifetime. The table borrow ends before this returns, so
/// callers may enter JSC (which may call back into code that asks for atoms)
/// while they use it.
#[inline]
pub(crate) fn atom_raw(name: &'static str) -> sys::JSStringRef {
    atom_raw_with(crate::engine::callback_tls(), name)
}

/// [`atom_raw`] with the thread's `CallbackTls` already looked up: checks the
/// const-TLS 64-entry direct-mapped cache in ~3 instructions before falling
/// back to the full `ATOMS` table.
#[inline]
pub(crate) fn atom_raw_with(tls: &crate::engine::CallbackTls, name: &'static str) -> sys::JSStringRef {
    let ptr = name.as_ptr() as usize;
    let len = name.len();
    let idx = ((ptr >> 2).wrapping_mul(0x9e37_79b9_7f4a_7c15usize) ^ len) & (crate::engine::ATOM_CACHE_SIZE - 1);
    // SAFETY: `!Send`, single-threaded TLS; no reference into `atom_cache` escapes.
    let entry = unsafe { (*tls.atom_cache.get())[idx] };
    if entry.ptr == ptr && entry.len == len && !entry.raw.is_null() {
        return entry.raw;
    }
    atom_raw_slow(tls, idx, name)
}

#[cold]
#[inline(never)]
fn atom_raw_slow(tls: &crate::engine::CallbackTls, idx: usize, name: &'static str) -> sys::JSStringRef {
    let ptr = name.as_ptr() as usize;
    let len = name.len();
    let key = (ptr, len);
    let raw = ATOMS.with(|a| {
        if let Some(s) = a.borrow().get(&key) {
            return s.as_raw();
        }
        let s = JsString::new(name);
        let raw = s.as_raw();
        a.borrow_mut().insert(key, s);
        raw
    });
    // SAFETY: `ATOMS` keeps `raw` alive for this thread's lifetime.
    unsafe {
        (*tls.atom_cache.get())[idx] = crate::engine::AtomCacheEntry { ptr, len, raw };
    }
    raw
}

/// Returns a cached JSC string for a static name (property names, event types).
/// Cached per thread for the thread's lifetime.
pub fn atom(name: &'static str) -> JsString {
    // SAFETY: a live string owned by the thread's table; retained here.
    unsafe { JsString::from_raw_borrowed(atom_raw(name)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atoms_are_made_once_per_name() {
        const NAME: &str = "listeners";
        let a = atom_raw(NAME);
        assert_eq!(atom_raw(NAME), a);
        assert!(atom(NAME).eq_str("listeners"));
        // A name at another address is another entry with equal contents.
        let other: &'static str = Box::leak(String::from("listeners").into_boxed_str());
        let b = atom_raw(other);
        assert_ne!(a, b);
        assert_eq!(unsafe { utf16_of(a) }, unsafe { utf16_of(b) });
    }

    #[test]
    fn roundtrips_utf8_utf16_and_nul() {
        for s in ["", "abc", "žabe 🐸", "a\0b", &"x".repeat(1000)] {
            let j = JsString::new(s);
            assert_eq!(j.to_string(), s);
            assert!(j.eq_str(s));
        }
        assert!(!JsString::new("ab").eq_str("abc"));
    }

    #[test]
    fn utf16_conversions_of_mostly_ascii_text_match_the_standard_ones() {
        let ascii = "<div class=\"card\">Name</div>".repeat(40);
        // Every kind of character and a lone surrogate of each half, at every place in a block
        // and across the blocks' edges.
        for special in ["Č", "ž", "€", "🐸", "\u{7f}", "\u{80}"] {
            for at in (0..70).chain([127, 128, 129, 500]) {
                let text = format!("{}{special}{}{special}{special}", &ascii[..at], &ascii[at..]);
                let units: Vec<u16> = text.encode_utf16().collect();
                assert_eq!(utf16_units(&text), units, "{special} at {at}");
                assert_eq!(utf16_to_string(&units), text, "{special} at {at}");
            }
        }
        for lone in [0xD800u16, 0xDBFF, 0xDC00, 0xDFFF] {
            for at in (0..70).chain([127, 128, 129]) {
                let mut units: Vec<u16> = ascii.encode_utf16().collect();
                units.insert(at, lone);
                units.push(lone);
                assert_eq!(utf16_to_string(&units), String::from_utf16_lossy(&units), "{lone:#x} at {at}");
                // A pair split by a block's edge stays a pair.
                units.insert(at + 1, 0xDC01);
                assert_eq!(utf16_to_string(&units), String::from_utf16_lossy(&units), "{lone:#x} and a low at {at}");
            }
        }
        assert_eq!(utf16_to_string(&[]), "");
        assert!(utf16_units("").is_empty());
    }

    #[test]
    fn utf16_units_match_encode_utf16_without_growth() {
        // 1-, 2-, 3- and 4-byte UTF-8 (the last needs a surrogate pair), NUL,
        // and the extremes of each encoding length.
        let mixed = "a\0ž€🐸".repeat(300);
        let edges = "\u{7f}\u{80}\u{7ff}\u{800}\u{ffff}\u{10000}\u{10ffff}";
        let cjk = "漢字テキスト".repeat(1000);
        for s in ["", "a", "ž", "€", "🐸", "a\0b", edges, mixed.as_str(), cjk.as_str()] {
            let expected: Vec<u16> = s.encode_utf16().collect();
            assert_eq!(utf16_len(s), expected.len(), "{s:?}");
            let units = utf16_units(s);
            assert_eq!(units, expected, "{s:?}");
            assert!(units.capacity() >= units.len(), "{s:?}");
        }
    }

    #[test]
    fn large_multibyte_strings_roundtrip() {
        for unit in ["x", "žabe 🐸 ", "€\0", "漢字テキスト"] {
            let s = unit.repeat((5 << 20) / unit.len());
            let j = JsString::new(&s);
            assert_eq!(j.len_utf16(), s.encode_utf16().count());
            assert!(j.eq_str(&s));
            assert_eq!(j.to_string(), s);
        }
    }
}
