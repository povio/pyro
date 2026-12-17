//! `data:` URL processing (Fetch §4.1 "data: URL processor").

use ::data_url::DataUrl;
use bytes::Bytes;
use url::Url;

/// Returns (mime type with parameters, body) or None if malformed.
pub fn parse(url: &Url) -> Option<(String, Bytes)> {
    if url.scheme() != "data" {
        return None;
    }
    parse_str(url.as_str())
}

/// [`parse`] of a URL already serialized (`Url::as_str`, or a string the
/// `url` crate produced): its text is all a `data:` URL holds, so a caller
/// with the string skips parsing it again (fonts inlined as `data:` URLs
/// run to megabytes).
pub fn parse_str(s: &str) -> Option<(String, Bytes)> {
    // Fast path: plain lowercase `data:[<type>/<subtype>];base64,<canonical-b64>`
    // skips `DataUrl::process` MIME allocation/re-serialization and uses SIMD base64 decoding.
    if let Some((header, body)) = s.strip_prefix("data:").and_then(|rest| rest.split_once(',')) {
        if let Some(mime) = fast_plain_base64_mime(header) {
            if let Some(decoded) = decode_plain_base64(body) {
                return Some((mime.to_owned(), Bytes::from(decoded)));
            }
        }
    }
    let url = DataUrl::process(s).ok()?;
    if let Some(body) = plain_base64(s) {
        return Some((url.mime_type().to_string(), Bytes::from(body)));
    }
    let (body, _fragment) = url.decode_to_vec().ok()?;
    Some((url.mime_type().to_string(), Bytes::from(body)))
}

/// Returns the canonical Fetch MIME string for a plain `;base64` header with no
/// parameters, uppercase, whitespace, or `#` fragment; `None` delegates to `DataUrl::process`.
#[inline]
fn fast_plain_base64_mime(header: &str) -> Option<&str> {
    let mime = header.strip_suffix(";base64")?;
    if mime.is_empty() {
        return Some("text/plain;charset=US-ASCII");
    }
    let (ty, sub) = mime.split_once('/')?;
    if ty.is_empty() || sub.is_empty() {
        return None;
    }
    let is_lower_token = |b: u8| {
        b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(
                b,
                b'!' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
            )
    };
    if ty.bytes().all(is_lower_token) && sub.bytes().all(is_lower_token) {
        Some(mime)
    } else {
        None
    }
}

/// [`parse_str`] from an unparsed `data:` URL string preserving ASCII tabs and newlines in a
/// non-base64 payload (`body` after `,`, before any `#` fragment).
pub fn parse_raw_str(s: &str) -> Option<(String, Bytes)> {
    let url = DataUrl::process(s).ok()?;
    let (header, rest) = s.split_once(',')?;
    if header.trim_end().to_ascii_lowercase().ends_with(";base64") {
        let (body, _fragment) = url.decode_to_vec().ok()?;
        return Some((url.mime_type().to_string(), Bytes::from(body)));
    }
    let payload = rest.split_once('#').map_or(rest, |(b, _)| b);
    let body = percent_encoding::percent_decode_str(payload).collect::<Vec<u8>>();
    Some((url.mime_type().to_string(), Bytes::from(body)))
}

/// The body of a `data:` URL whose header ends in `;base64` and whose body is base64 as an
/// encoder writes it (whole quads of the alphabet, `=` padding only at the end): decoded in one
/// pass, several times the speed of the forgiving decoder, which takes every other URL (white
/// space, percent escapes, missing padding, a fragment). `None`: not such a URL, the forgiving
/// decoder decides. A photo given as a `data:` URL is 100 KB of it.
fn plain_base64(s: &str) -> Option<Vec<u8>> {
    let (header, body) = s.strip_prefix("data:")?.split_once(',')?;
    if !header.ends_with(";base64") || header.contains('#') {
        return None;
    }
    decode_plain_base64(body)
}

fn decode_plain_base64(body: &str) -> Option<Vec<u8>> {
    use base64::engine::{general_purpose, DecodePaddingMode, Engine as _, GeneralPurpose};
    // Unused bits of the last quad are dropped, as forgiving-base64 drops them.
    const ENGINE: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        general_purpose::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    );
    let bytes = body.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    #[cfg(target_arch = "aarch64")]
    {
        // Leave at least the final 4-byte quad (which may carry `=` padding) for `ENGINE`.
        if bytes.len() >= 68 {
            if let Some(decoded) = decode_plain_base64_neon(bytes, &ENGINE) {
                return Some(decoded);
            }
            return None;
        }
    }
    ENGINE.decode(bytes).ok()
}

#[cfg(target_arch = "aarch64")]
fn decode_plain_base64_neon(bytes: &[u8], engine: &base64::engine::GeneralPurpose) -> Option<Vec<u8>> {
    use base64::engine::Engine as _;
    use std::arch::aarch64::*;

    const fn make_lo_lut() -> [u8; 64] {
        let mut t = [0x80u8; 64];
        t[b'+' as usize] = 62;
        t[b'/' as usize] = 63;
        let mut i = 0;
        while i < 10 {
            t[b'0' as usize + i] = (52 + i) as u8;
            i += 1;
        }
        t
    }
    const fn make_hi_lut() -> [u8; 64] {
        let mut t = [0x80u8; 64];
        let mut i = 0;
        while i < 26 {
            t[(b'A' - 64) as usize + i] = i as u8;
            t[(b'a' - 64) as usize + i] = (26 + i) as u8;
            i += 1;
        }
        t
    }
    const LO_LUT: [u8; 64] = make_lo_lut();
    const HI_LUT: [u8; 64] = make_hi_lut();

    let max_out = (bytes.len() / 4) * 3;
    let mut out = Vec::with_capacity(max_out);
    // Keep at least the final quad for `engine` so `=` padding and trailing bits match exactly.
    let simd_limit = (bytes.len() - 4) & !63usize;

    // SAFETY: aarch64 always supports NEON; `bytes` has at least `simd_limit` bytes and `out`
    // has capacity `(bytes.len() / 4) * 3 >= (simd_limit / 4) * 3`.
    let ok = unsafe {
        let lo_tbl = uint8x16x4_t(
            vld1q_u8(LO_LUT.as_ptr()),
            vld1q_u8(LO_LUT.as_ptr().add(16)),
            vld1q_u8(LO_LUT.as_ptr().add(32)),
            vld1q_u8(LO_LUT.as_ptr().add(48)),
        );
        let hi_tbl = uint8x16x4_t(
            vld1q_u8(HI_LUT.as_ptr()),
            vld1q_u8(HI_LUT.as_ptr().add(16)),
            vld1q_u8(HI_LUT.as_ptr().add(32)),
            vld1q_u8(HI_LUT.as_ptr().add(48)),
        );
        let v64 = vdupq_n_u8(64);
        let mut err_acc = vdupq_n_u8(0);
        let mut src = bytes.as_ptr();
        let src_end = src.add(simd_limit);
        let mut dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();

        while src < src_end {
            let v = vld4q_u8(src);
            let s0 = vorrq_u8(vqtbl4q_u8(lo_tbl, v.0), vqtbl4q_u8(hi_tbl, vsubq_u8(v.0, v64)));
            let s1 = vorrq_u8(vqtbl4q_u8(lo_tbl, v.1), vqtbl4q_u8(hi_tbl, vsubq_u8(v.1, v64)));
            let s2 = vorrq_u8(vqtbl4q_u8(lo_tbl, v.2), vqtbl4q_u8(hi_tbl, vsubq_u8(v.2, v64)));
            let s3 = vorrq_u8(vqtbl4q_u8(lo_tbl, v.3), vqtbl4q_u8(hi_tbl, vsubq_u8(v.3, v64)));

            // Bit 7 is 0 iff every input byte was in the 64-char base64 alphabet (ASCII < 128 and LUT != 0x80).
            let raw_or = vorrq_u8(vorrq_u8(v.0, v.1), vorrq_u8(v.2, v.3));
            let val_or = vorrq_u8(vorrq_u8(s0, s1), vorrq_u8(s2, s3));
            err_acc = vorrq_u8(err_acc, vorrq_u8(raw_or, val_or));

            let b0 = vorrq_u8(vshlq_n_u8::<2>(s0), vshrq_n_u8::<4>(s1));
            let b1 = vorrq_u8(vshlq_n_u8::<4>(s1), vshrq_n_u8::<2>(s2));
            let b2 = vorrq_u8(vshlq_n_u8::<6>(s2), s3);
            vst3q_u8(dst, uint8x16x3_t(b0, b1, b2));

            src = src.add(64);
            dst = dst.add(48);
        }
        let valid = (vmaxvq_u8(err_acc) & 0x80) == 0;
        if valid {
            out.set_len((simd_limit / 4) * 3);
        }
        valid
    };
    if !ok {
        return None;
    }
    let rem = &bytes[simd_limit..];
    // `rem.len()` is a multiple of 4 and at most 64 (so decoded tail is at most 48 bytes).
    let mut tail = [0u8; 48];
    let n = engine.decode_slice(rem, &mut tail).ok()?;
    out.extend_from_slice(&tail[..n]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn data_urls() {
        let (m, b) = parse(&Url::parse("data:,Hello%2C%20World!").unwrap()).unwrap();
        assert_eq!(m, "text/plain;charset=US-ASCII");
        assert_eq!(&b[..], b"Hello, World!");
        let (m, b) = parse(&Url::parse("data:text/html;base64,PGI+aGk8L2I+").unwrap()).unwrap();
        assert_eq!(m, "text/html");
        assert_eq!(&b[..], b"<b>hi</b>");
        let (_, b) = parse(&Url::parse("data:;base64,YQ==").unwrap()).unwrap();
        assert_eq!(&b[..], b"a");
        assert!(parse(&Url::parse("data:text/plain;base64,%%%").unwrap()).is_none());
    }

    #[test]
    fn media_type_and_payload_follow_fetch_serialization() {
        let input = r#"data:TEXT/PLAIN; Foo="a;b";foo=ignored;BaR=x;,A%2b%23#fragment"#;
        let (mime, bytes) = parse_str(input).unwrap();
        assert_eq!(mime, r#"text/plain;foo="a;b";bar=x"#);
        assert_eq!(bytes.as_ref(), b"A+#");
        let (mime, bytes) = parse_str("data:not-a-type,one?two#three").unwrap();
        assert_eq!(mime, "text/plain;charset=US-ASCII");
        assert_eq!(bytes.as_ref(), b"one?two");
        let (mime, bytes) = parse_raw_str("data:text/html,\n<img src='http://h.test/gr\neen.png?<'>#frag").unwrap();
        assert_eq!(mime, "text/html");
        assert_eq!(bytes.as_ref(), b"\n<img src='http://h.test/gr\neen.png?<'>");
    }

    /// The one-pass decoder gives what the forgiving one does wherever it answers, and leaves
    /// the rest to it.
    #[test]
    fn plain_base64_bodies_decode_as_the_forgiving_decoder_decodes_them() {
        let forgiving = |s: &str| DataUrl::process(s).ok()?.decode_to_vec().ok().map(|(body, _)| body);
        let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        for len in [0, 1, 2, 3, 4, 5, 6, 255, 999, 1000] {
            use base64::Engine as _;
            let body = base64::engine::general_purpose::STANDARD.encode(&bytes[..len]);
            let url = format!("data:image/jpeg;base64,{body}");
            assert_eq!(plain_base64(&url).as_deref(), Some(&bytes[..len]), "{len}");
            assert_eq!(parse_str(&url).unwrap().1.as_ref(), &bytes[..len], "{len}");
            assert_eq!(forgiving(&url).as_deref(), Some(&bytes[..len]), "{len}");
        }
        // Taken by the one-pass decoder only when it agrees; every answer is the forgiving one's.
        for url in [
            "data:;base64,YR==", "data:;base64,YQ==", "data:;base64,YWJj", "data:;base64,YQ=a", "data:;base64,Y===",
            "data:;base64,====", "data:;base64,YWJ=", "data:;base64,Y Q=", "data:;base64,YQ%3D", "data:;base64,YWJj#abc",
            "data:;base64,YW-j", "data:;BASE64,YWJj", "data:;base64 ,YWJj", "data:text/plain,YWJj", "data:;base64,YWJjZA",
            "data:x;base64;base64,YWJj", "data:#;base64,YWJj",
        ] {
            let expected = forgiving(url);
            assert_eq!(parse_str(url).map(|(_, body)| body.to_vec()), expected, "{url}");
            if let Some(body) = plain_base64(url) {
                assert_eq!(Some(body), expected, "{url}");
            }
        }
    }

    #[test]
    fn forgiving_base64_ignores_ascii_whitespace_and_unused_bits() {
        for input in ["data:;base64,YR==", "data:;BASE64,Y%20R", "data:;base64 ,Y%0CR=="] {
            assert_eq!(parse_str(input).unwrap().1.as_ref(), b"a");
        }
        for input in ["data:;base64,Y", "data:;base64,YQ===", "data:;base64,Y-Q="] {
            assert!(parse_str(input).is_none());
        }
    }

    #[test]
    fn simd_base64_matches_forgiving_across_boundaries_and_invalid_lanes() {
        use base64::Engine as _;
        let forgiving = |s: &str| DataUrl::process(s).ok().and_then(|u| Some((u.mime_type().to_string(), u.decode_to_vec().ok()?.0)));
        let raw: Vec<u8> = (0..300u32).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        for len in [47, 48, 49, 50, 51, 52, 95, 96, 97, 98, 99, 144, 192, 193, 255, 256, 300] {
            let b64 = base64::engine::general_purpose::STANDARD.encode(&raw[..len]);
            let url = format!("data:image/svg+xml;base64,{b64}");
            let (mime, body) = parse_str(&url).unwrap();
            let (emime, ebody) = forgiving(&url).unwrap();
            assert_eq!(mime, emime, "len={len}");
            assert_eq!(body.as_ref(), &ebody[..], "len={len}");
        }
        // Invalid byte at every position in a 64-byte SIMD block must be rejected by plain_base64.
        let valid_b64 = base64::engine::general_purpose::STANDARD.encode(&raw[..120]);
        for bad in [b'=', b'-', b'_', b'@', b' ', b'!', b'~', b'\x00', b'\x7f'] {
            for pos in [0, 1, 2, 3, 15, 16, 31, 32, 47, 48, 63] {
                let mut mutated = valid_b64.as_bytes().to_vec();
                mutated[pos] = bad;
                let s = format!("data:application/octet-stream;base64,{}", std::str::from_utf8(&mutated).unwrap());
                assert!(plain_base64(&s).is_none(), "bad={bad:#x} pos={pos}");
                assert_eq!(parse_str(&s).map(|(m, b)| (m, b.to_vec())), forgiving(&s), "bad={bad:#x} pos={pos}");
            }
        }
        // Non-ASCII UTF-8 bytes in a SIMD block must also be rejected.
        let mut with_utf8 = valid_b64[..128].to_owned();
        with_utf8.replace_range(10..12, "é"); // 2-byte UTF-8, keeps byte length multiple of 4
        let s = format!("data:text/plain;base64,{with_utf8}");
        assert!(plain_base64(&s).is_none());
        assert!(parse_str(&s).is_none());
    }
}
