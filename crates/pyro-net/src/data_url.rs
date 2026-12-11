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
    let url = DataUrl::process(s).ok()?;
    if let Some(body) = plain_base64(s) {
        return Some((url.mime_type().to_string(), Bytes::from(body)));
    }
    let (body, _fragment) = url.decode_to_vec().ok()?;
    Some((url.mime_type().to_string(), Bytes::from(body)))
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
    use base64::engine::{general_purpose, DecodePaddingMode, Engine as _, GeneralPurpose};
    // Unused bits of the last quad are dropped, as forgiving-base64 drops them.
    const ENGINE: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        general_purpose::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    );
    let (header, body) = s.strip_prefix("data:")?.split_once(',')?;
    if !header.ends_with(";base64") || header.contains('#') || body.len() % 4 != 0 {
        return None;
    }
    ENGINE.decode(body).ok()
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
}
