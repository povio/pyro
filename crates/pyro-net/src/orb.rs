//! Opaque Response Blocking (ORB, "CORB++"): Fetch "opaque-response-safelist check"
//! (https://github.com/whatwg/fetch/pull/1442, https://github.com/annevk/orb), in the
//! conservative form Chrome ships as "ORB v0.1": it blocks what CORB blocked and returns a
//! network error where CORB returned an empty body.
//!
//! A `no-cors` request to another origin gets an opaque response whose bytes script never
//! sees, but a `<script>`, `<img>`, `<audio>`, `<video>` or `<link rel=preload>` still consumes
//! them, so side channels (a syntax error, a decoded size) can leak a cross-origin HTML, JSON or
//! XML document. This check turns such a response into a network error. It only ever turns an
//! opaque response into an error, never the reverse.
//!
//! The last step of the draft (the whole body parses as JavaScript and not as JSON) is not
//! implemented. Chrome's shipped "ORB v0.1" does CORB's confirmation sniff of the first
//! [`SNIFF_LEN`] bytes instead, and so does this: a response declared HTML, XML, JSON or
//! `text/plain` is blocked when those bytes are an HTML or XML document or start a JSON value,
//! anything else is allowed (Chrome 158 loads `"secret"`, `12345` and `[1,2,3]` under `text/plain`,
//! and so does this). What is lost against the draft: a response of another type (or of none) that
//! is neither JavaScript nor an image nor media (a font, a `text/plain` list of words, a JSON
//! scalar) reaches a `<script>` as before (`fetch/orb/tentative/known-mime-type`, which Chrome
//! fails too). The draft's step needs a JavaScript parser, and JavaScriptCore's has inputs it takes
//! exponential time and memory on (`(a=[` x16 takes seconds, 28 nested `[` ran to 15 GB), which no
//! size or nesting bound covers and no thread can be stopped from: a parser on the network side
//! is a denial of service for the whole process (Chrome parses in a sandboxed utility process it
//! can kill). It also needs the whole body, which holds the response head: Chrome resolves a
//! trickled no-cors `fetch()` at once, and so does this.
//!
//! "Cross-origin" is Fetch's: a request whose origin is opaque (serialises to "null": a sandboxed
//! document without `allow-same-origin`, a `file:` or `data:` page) has no origin a response can
//! match, so its `no-cors` responses are opaque and are checked, even those of the server the
//! document came from (Chrome 158, measured, blocks the same responses for a sandboxed iframe and
//! for a `file:` page). A request with no origin at all is the browser's own and is not checked.
//!
//! A `no-cors` `fetch()` is checked too, but a block leaves an opaque response with an empty body
//! instead of a network error, as in Chrome (`client::orb_neuters`).
//!
//! A response whose first bytes are a JSON parser breaker (`)]}'`, `{}&&`, `{} &&`: syntax errors
//! as a script) is blocked whatever its type except `text/css`, as CORB did.
//!
//! The check is staged so the client buffers only until it can decide: [`start`] needs no body and
//! [`Gate::finish`] the first [`SNIFF_LEN`] decoded bytes (a `fetch()` head is delivered before
//! that: only its body waits).
//!
//! A media element's later range request (`Range: bytes=N-`, N > 0) is not sniffed again (the
//! bytes at an offset are not a container header) when the element's first request for that URL
//! was let through as media ([`MediaSeen::remember`]); a range request for a URL not known as media
//! is checked like a first one, which a seek in a response the server serves whole passes.

use http::HeaderMap;

use crate::request::{is_javascript_mime, is_json_mime};

/// How many leading body bytes the sniffing stage looks at.
pub const SNIFF_LEN: usize = 1024;

/// The CDP/Chrome error text of a blocked response.
pub const BLOCKED: &str = "net::ERR_BLOCKED_BY_ORB";

/// Fetch "no-cors media request state" (the "N/A" one is the absence of a media element).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Media {
    /// Not a media element's request.
    No,
    /// A `fetch()` request (empty destination): may be relayed by a service worker to a media
    /// element or stored in Cache Storage, so audio/video sniffing is allowed on 200/206 while
    /// non-media responses still go through the ordinary checks.
    Fetch,
    /// A media element's first request: the response must sniff as audio or video.
    Initial,
    /// A media element's later range request (the element already holds a response that
    /// sniffed as media): any body that is not blocked by type is let through.
    Subsequent,
}

/// What the head of a response decides.
#[derive(Debug)]
pub enum Start {
    Allow,
    Block,
    /// Needs the first body bytes: pass them to [`Gate::finish`].
    Sniff(Gate),
}

/// A response waiting for its first bytes.
#[derive(Debug)]
pub struct Gate {
    status: u16,
    essence: String,
    nosniff: bool,
    media: Media,
}

/// The `opaque-response-safelisted` types: JavaScript, `text/css`, `image/svg+xml`.
fn safelisted(essence: &str) -> bool {
    is_javascript_mime(essence) || essence == "text/css" || essence == "image/svg+xml"
}

fn is_html(essence: &str) -> bool {
    essence == "text/html"
}

fn is_xml(essence: &str) -> bool {
    // `application/dash+xml`: see NEVER_SNIFFED.
    essence == "text/xml" || essence == "application/xml" || (essence.ends_with("+xml") && essence != "application/dash+xml")
}

/// HTML, JSON or XML MIME type (MIME Sniffing).
fn blocklisted(essence: &str) -> bool {
    is_html(essence) || is_json_mime(essence) || is_xml(essence)
}

/// The `opaque-blocklisted-never-sniffed` essences, sorted for a binary search.
///
/// Not in it, against the draft: `application/dash+xml` (a video manifest). Chrome 158 treats it
/// as neither XML nor never-sniffed (a `nosniff` image labelled so loads: `fetch/corb/
/// img-mime-types-coverage` expects that, `fetch/orb/tentative/` of the same name the opposite and
/// Chrome fails it); we follow Chrome. It is not readable either way: only the image decoder, a
/// script parser (it is not JavaScript) or a media element ever sees an opaque body.
const NEVER_SNIFFED: &[&str] = &[
    "application/gzip",
    "application/msexcel",
    "application/mspowerpoint",
    "application/msword",
    "application/msword-template",
    "application/pdf",
    "application/vnd.apple.mpegurl",
    "application/vnd.ces-quickpoint",
    "application/vnd.ces-quicksheet",
    "application/vnd.ces-quickword",
    "application/vnd.ms-excel",
    "application/vnd.ms-excel.sheet.macroenabled.12",
    "application/vnd.ms-powerpoint",
    "application/vnd.ms-powerpoint.presentation.macroenabled.12",
    "application/vnd.ms-word",
    "application/vnd.ms-word.document.12",
    "application/vnd.ms-word.document.macroenabled.12",
    "application/vnd.msword",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.openxmlformats-officedocument.presentationml.template",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.template",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template",
    "application/vnd.presentation-openxml",
    "application/vnd.presentation-openxmlm",
    "application/vnd.spreadsheet-openxml",
    "application/vnd.wordprocessing-openxml",
    "application/x-gzip",
    "application/x-protobuf",
    "application/x-protobuffer",
    "application/zip",
    "audio/mpegurl",
    "multipart/byteranges",
    "multipart/signed",
    "text/csv",
    "text/event-stream",
    "text/vtt",
];

/// Runs steps 1-6 without allocating `Gate` when a decision is already final.
fn start_head(status: u16, essence: &str, headers: &HeaderMap, nosniff: bool, media: Media) -> Option<Decision> {
    if !essence.is_empty() {
        // `text/css` is the one safelisted type that is never sniffed: a stylesheet may start with
        // anything a parser breaker does (the other two are checked for the breaker below).
        if essence == "text/css" {
            return Some(Decision::Allow);
        }
        if !safelisted(essence) {
            if NEVER_SNIFFED.binary_search(&essence).is_ok() {
                return Some(Decision::Block);
            }
            if status == 206 && blocklisted(essence) {
                return Some(Decision::Block);
            }
            if nosniff && (blocklisted(essence) || essence == "text/plain") {
                return Some(Decision::Block);
            }
        }
    }
    if media == Media::Subsequent {
        return Some(Decision::Allow);
    }
    // "Validate a partial response given 0": a 206 must start at byte 0 of the resource.
    if status == 206 && !content_range_starts_at_zero(headers) {
        return Some(Decision::Block);
    }
    None
}

/// Steps 1-6 of the opaque-response-safelist check: the response head alone. `essence` is the
/// lowercased essence of the extracted MIME type, empty when extracting it failed.
pub fn start(
    status: u16,
    essence: &str,
    headers: &HeaderMap,
    nosniff: bool,
    media: Media,
) -> Start {
    match start_head(status, essence, headers, nosniff, media) {
        Some(Decision::Allow | Decision::AllowMedia) => Start::Allow,
        Some(Decision::Block) => Start::Block,
        None => Start::Sniff(Gate { status, essence: essence.to_owned(), nosniff, media }),
    }
}

/// Whole-body ORB check (steps 1-17) without allocating a `Gate` when the body is already available.
pub fn check_whole(
    status: u16,
    essence: &str,
    headers: &HeaderMap,
    nosniff: bool,
    media: Media,
    bytes: &[u8],
) -> Decision {
    if let Some(d) = start_head(status, essence, headers, nosniff, media) {
        return d;
    }
    finish_with_essence(status, essence, nosniff, media, bytes)
}

/// `Content-Range: bytes 0-N/total` (total a number or `*`).
fn content_range_starts_at_zero(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(http::header::CONTENT_RANGE).and_then(|v| v.to_str().ok()) else { return false };
    let Some(range) = value.trim_matches(|c| c == ' ' || c == '\t').strip_prefix("bytes ") else { return false };
    let Some((span, total)) = range.trim_start_matches(' ').split_once('/') else { return false };
    let Some((first, last)) = span.split_once('-') else { return false };
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    number(first) && number(last) && first.parse::<u64>() == Ok(0) && (total == "*" || number(total))
}

/// What the first bytes decide.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allowed as a media element's first response, because it sniffed as audio or video: the
    /// caller remembers the URL ([`MediaSeen::remember`]) for the element's range requests.
    AllowMedia,
    Block,
}

impl Gate {
    /// Steps 7-17: `bytes` are the first up to [`SNIFF_LEN`] decoded body bytes (fewer only when
    /// the body is shorter).
    pub fn finish(&self, bytes: &[u8]) -> Decision {
        finish_with_essence(self.status, self.essence.as_str(), self.nosniff, self.media, bytes)
    }
}

fn finish_with_essence(status: u16, essence: &str, nosniff: bool, media: Media, bytes: &[u8]) -> Decision {
    // A JSON parser breaker is a syntax error as a script and no image, media or stylesheet
    // (CORB blocked it whatever the type; the draft would let a JavaScript or SVG one through).
    if starts_with_parser_breaker(bytes) {
        return Decision::Block;
    }
    if safelisted(essence) {
        return Decision::Allow;
    }
    if sniffs_as_audio_video(bytes) {
        return if (media == Media::Initial || media == Media::Fetch) && (status == 200 || status == 206) {
            if media == Media::Initial { Decision::AllowMedia } else { Decision::Allow }
        } else {
            Decision::Block
        };
    }
    if matches!(media, Media::Initial | Media::Subsequent) {
        return Decision::Block;
    }
    if sniffs_as_image(bytes) {
        return Decision::Allow;
    }
    // Made this late because images and media are sniffed whatever their type or `nosniff`.
    if nosniff {
        return Decision::Block;
    }
    let ok = (200..300).contains(&status);
    // No MIME type to judge by: allowed when the status is ok. The draft checks the status
    // first, which blocks an unlabelled error status, and so does this.
    if essence.is_empty() {
        return if ok { Decision::Allow } else { Decision::Block };
    }
    if essence.starts_with("audio/") || essence.starts_with("image/") || essence.starts_with("video/") {
        return Decision::Block;
    }
    // The draft blocks every error response here. Chrome does it for the protected types only
    // (measured, headless 158 with `OpaqueResponseBlockingErrorsForAllFetches`: a 404 or 500 of
    // HTML, JSON, XML or `text/plain` markup is an error; a 404 `text/plain`, `image/png` or
    // `text/javascript` is not): an HTML, JSON or XML error page, or one that is plainly markup
    // or JSON. Another error body is let through and not parsed. (A blocked `fetch()` is an
    // opaque response with an empty body, so the draft's stricter rule costs a page nothing.)
    if !ok {
        return if blocklisted(essence) || (essence == "text/plain" && confirms_protected(essence, bytes)) {
            Decision::Block
        } else {
            Decision::Allow
        };
    }
    // Plainly HTML, XML or JSON under a protected type or `text/plain`: blocked from the first
    // bytes; anything else is let through (see the module comment).
    if (blocklisted(essence) || essence == "text/plain") && confirms_protected(essence, bytes) {
        return Decision::Block;
    }
    Decision::Allow
}

/// URLs whose first response sniffed as media, newest last: a media element's later range
/// requests to one of them are "subsequent" (the draft asks for this to be verified by a
/// trustworthy process; here by the network client's own record, never by a request header alone).
/// One per network client, so per browser context, like its HTTP cache and cookie jar: what one
/// context played says nothing about another context's request for the same URL.
#[derive(Default)]
pub struct MediaSeen {
    has_any: std::sync::atomic::AtomicBool,
    urls: std::sync::Mutex<Vec<String>>,
}

/// The most URLs kept by [`MediaSeen::remember`].
const MEDIA_KEPT: usize = 64;

impl MediaSeen {
    pub fn remember(&self, url: &str) {
        let mut kept = self.urls.lock().unwrap_or_else(|e| e.into_inner());
        if !kept.iter().any(|u| u == url) {
            if kept.len() >= MEDIA_KEPT {
                kept.remove(0);
            }
            kept.push(url.to_owned());
            self.has_any.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub fn verified(&self, url: &str) -> bool {
        if !self.has_any.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        self.urls.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|u| u == url)
    }
}

/// Leading whitespace and a UTF-8 byte order mark dropped.
fn trimmed(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let start = bytes.iter().position(|&b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)).unwrap_or(bytes.len());
    &bytes[start..]
}

/// A JSON security prefix that is a syntax error as a script: `)]}'`, `{}&&`, `{} &&`.
fn starts_with_parser_breaker(bytes: &[u8]) -> bool {
    let t = trimmed(bytes);
    t.starts_with(b")]}'") || t.starts_with(b"{}&&") || t.starts_with(b"{} &&")
}

/// Skips the leading HTML comments of `t` the way Chrome's HTML sniff does (measured, 158): a
/// complete `<!-- ... -->` is skipped together with the rest of the line its `-->` ends on (a
/// script reads the line after `<!--` as a one-line comment, so what follows `-->` on that line is
/// not a document's start: `<!--/*--><html>` is valid JavaScript), then again for the next one. An
/// unterminated `<!--` is not skipped (`None`: the document is not shown to be HTML).
fn skip_html_comments(mut t: &[u8]) -> Option<&[u8]> {
    loop {
        t = trimmed(t);
        if !t.starts_with(b"<!--") {
            return Some(t);
        }
        let end = t[4..].windows(3).position(|w| w == b"-->")? + 4 + 3;
        let rest = &t[end..];
        t = rest.iter().position(|&b| b == b'\n' || b == b'\r').map_or(&[][..], |i| &rest[i..]);
    }
}

/// CORB's confirmation sniff: do the first bytes of a response declared `essence` show it is
/// the HTML, XML or JSON the type says? As Chrome's (measured, 158): an HTML signature is looked
/// for after the leading comments ([`skip_html_comments`]); a `<?xml` is looked for at the start
/// only.
fn confirms_protected(essence: &str, bytes: &[u8]) -> bool {
    let t = trimmed(bytes);
    if skip_html_comments(t).is_some_and(starts_like_html) {
        return true;
    }
    match t.first() {
        // A document declared XML starts with any element, a declaration or a doctype (pyro: Chrome
        // lets an arbitrary root element through; this is the stricter reading), `<?xml` of any
        // case starts one whatever its type. A comment is no element (`<!--` is not `<!x>`).
        Some(b'<') => {
            t.len() > 1
                && ((is_xml(essence) && !t.starts_with(b"<!--") && (t[1].is_ascii_alphabetic() || matches!(t[1], b'?' | b'!')))
                    || t[1..].len() >= 4 && t[1..5].eq_ignore_ascii_case(b"?xml"))
        }
        Some(b'{') => is_json_mime(essence) || starts_json_object(t),
        Some(b'[') => is_json_mime(essence),
        _ => false,
    }
}

/// An HTML signature (MIME Sniffing's "text/html" patterns, which Chrome matches as plain prefixes:
/// `<abc>` is an `<a`, `<bxx>` a `<b`, `<html5>` an `<html`; measured, 158), ASCII
/// case-insensitively, or `<!doctype html`.
fn starts_like_html(t: &[u8]) -> bool {
    if t.first() != Some(&b'<') {
        return false;
    }
    let mut lower = [0u8; 16];
    let n = (t.len() - 1).min(16);
    for (dst, &src) in lower[..n].iter_mut().zip(&t[1..1 + n]) {
        *dst = src.to_ascii_lowercase();
    }
    let lower = &lower[..n];
    const TAGS: &[&[u8]] = &[
        b"!doctype html", b"html", b"head", b"script", b"iframe", b"h1", b"div", b"font", b"table", b"a", b"style", b"title",
        b"b", b"body", b"br", b"p",
    ];
    TAGS.iter().any(|tag| lower.starts_with(tag))
}

/// `{`, whitespace, a string, whitespace, `:` (an object the sniff is sure about).
fn starts_json_object(t: &[u8]) -> bool {
    let mut i = 1;
    let ws = |i: &mut usize| {
        while matches!(t.get(*i).copied(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            *i += 1;
        }
    };
    ws(&mut i);
    if t.get(i) != Some(&b'"') {
        return false;
    }
    i += 1;
    while let Some(&c) = t.get(i) {
        i += 1;
        match c {
            b'\\' => i += 1,
            b'"' => {
                ws(&mut i);
                return t.get(i) == Some(&b':');
            }
            _ => {}
        }
    }
    // Cut inside the key by the sniff window: a key that long is JSON in practice.
    t.len() >= SNIFF_LEN
}

// ---------------------------------------------------------------------------------------
// MIME Sniffing: image type and audio or video type pattern matching.

fn sniffs_as_image(b: &[u8]) -> bool {
    b.starts_with(&[0, 0, 1, 0])
        || b.starts_with(&[0, 0, 2, 0])
        || b.starts_with(b"BM")
        || b.starts_with(b"GIF87a")
        || b.starts_with(b"GIF89a")
        || (b.len() >= 14 && &b[..4] == b"RIFF" && &b[8..14] == b"WEBPVP")
        || b.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
        || b.starts_with(&[0xff, 0xd8, 0xff])
        // Not in the mimesniff table, but formats the image decoders take: an unlabelled one
        // would otherwise be blocked as an `image/*` that did not sniff.
        || is_image_ftyp(b)
        || b.starts_with(&[0xff, 0x0a])
        || b.starts_with(&[0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a])
}

/// An ISO-BMFF `ftyp` box whose major brand is an image one (AVIF, HEIF).
fn is_image_ftyp(b: &[u8]) -> bool {
    b.len() >= 12 && &b[4..8] == b"ftyp" && matches!(&b[8..12], b"avif" | b"avis" | b"mif1" | b"msf1" | b"heic" | b"heix" | b"hevc" | b"hevx")
}

fn sniffs_as_audio_video(b: &[u8]) -> bool {
    b.starts_with(b".snd")
        || (b.len() >= 12 && &b[..4] == b"FORM" && &b[8..12] == b"AIFF")
        || b.starts_with(b"ID3")
        || b.starts_with(b"OggS\0")
        || b.starts_with(b"MThd\0\0\0\x06")
        || (b.len() >= 12 && &b[..4] == b"RIFF" && (&b[8..12] == b"AVI " || &b[8..12] == b"WAVE"))
        || b.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
        // FLAC and any ISO-BMFF file that is not an image: the containers the media pipeline plays
        // (mimesniff itself lists only `mp4` brands).
        || b.starts_with(b"fLaC")
        || (b.len() >= 12 && &b[4..8] == b"ftyp" && !is_image_ftyp(b))
        || is_mpeg_audio_frame(b)
}

/// MIME Sniffing "match an mp3 without ID3 tag" (two consecutive MPEG audio frames: a UTF-16 byte
/// order mark `FF FE` is a legal first header, so one frame proves nothing), or an ADTS (AAC)
/// header.
fn is_mpeg_audio_frame(b: &[u8]) -> bool {
    if b.len() >= 7 && b[0] == 0xff && b[1] & 0xf6 == 0xf0 && (b[2] >> 2) & 0x0f <= 12 {
        return true;
    }
    match mp3_frame_len(b) {
        Some(first) => b.get(first..).is_some_and(|rest| mp3_frame_len(rest).is_some()),
        None => false,
    }
}

/// The byte length of the MPEG audio frame whose header starts `b`, if it is a legal one.
fn mp3_frame_len(b: &[u8]) -> Option<usize> {
    if b.len() < 4 || b[0] != 0xff || b[1] & 0xe0 != 0xe0 {
        return None;
    }
    let (version, layer) = ((b[1] >> 3) & 3, (b[1] >> 1) & 3);
    let (bitrate, rate, padding) = ((b[2] >> 4) as usize, ((b[2] >> 2) & 3) as usize, usize::from((b[2] >> 1) & 1));
    // Version bits 3 = MPEG 1, 2 = MPEG 2, 0 = MPEG 2.5 (1 is reserved); layer bits 3, 2, 1 = I, II, III.
    if version == 1 || layer == 0 || bitrate == 0 || bitrate == 15 || rate == 3 {
        return None;
    }
    const V1: [[usize; 15]; 3] = [
        [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    ];
    const V2: [[usize; 15]; 2] = [
        [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let kbps = if version == 3 { V1[3 - layer as usize][bitrate] } else { V2[usize::from(layer != 3)][bitrate] };
    let hz = [44100, 48000, 32000][rate]
        / match version {
            3 => 1,
            2 => 2,
            _ => 4,
        };
    Some(match layer {
        3 => (12 * kbps * 1000 / hz + padding) * 4,
        1 if version != 3 => 72 * kbps * 1000 / hz + padding,
        _ => 144 * kbps * 1000 / hz + padding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: [u8; 10] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0];

    /// Whether a no-cors response of `status` and `essence` with `body` gets through.
    fn run(status: u16, essence: &str, nosniff: bool, media: Media, body: &[u8]) -> bool {
        match start(status, essence, &HeaderMap::new(), nosniff, media) {
            Start::Allow => true,
            Start::Block => false,
            // The client hands the check the first window only.
            Start::Sniff(gate) => match gate.finish(&body[..body.len().min(SNIFF_LEN)]) {
                Decision::Block => false,
                _ => true,
            },
        }
    }

    fn script(essence: &str, body: &[u8]) -> bool {
        run(200, essence, false, Media::No, body)
    }

    #[test]
    fn never_sniffed_list_is_sorted() {
        assert!(NEVER_SNIFFED.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn safelisted_types_pass_unless_a_parser_breaker() {
        assert!(script("text/javascript", b"window.x = 1;"));
        assert!(script("image/svg+xml", b"<svg/>"));
        assert!(run(200, "text/css", true, Media::No, b")]}'"));
        assert!(!script("application/javascript", b")]}'\nwindow.x = 1"));
        assert!(!script("image/svg+xml", b"  {} && x"));
    }

    #[test]
    fn blocked_by_type_alone() {
        assert!(!script("application/pdf", b"%PDF"));
        assert!(!script("text/csv", b"a,b"));
        assert!(!run(206, "application/json", false, Media::No, b"{}"));
        assert!(!run(200, "text/plain", true, Media::No, b"hello"));
        assert!(!run(200, "text/html", true, Media::No, b"x"));
        assert!(!run(200, "", true, Media::No, b"hello"));
        // An image mislabelled as HTML shows without `nosniff`, and not with it.
        assert!(run(200, "text/html", false, Media::No, &PNG));
        assert!(!run(200, "text/html", true, Media::No, &PNG));
        // With no type at all, `nosniff` does not hide an image.
        assert!(run(200, "", true, Media::No, &PNG));
    }

    #[test]
    fn confirmation_sniff_of_protected_types() {
        assert!(!script("text/html", b"<!DOCTYPE html><title>x"));
        assert!(!script("text/html", b"  \n<HTML>"));
        assert!(!script("text/plain", b"<?xml version=\"1.0\"?><a/>"));
        assert!(!script("application/json", b"[1, 2]"));
        assert!(!script("text/plain", b"{\"a\": 1}"));
        assert!(!script("application/xml", b"<root/>"));
        assert!(!script("text/html", b"{}&&"));
        // Not confirmed: a script mislabelled as HTML, JSONP served as JSON, plain words.
        assert!(script("text/html", b"window.has_executed_script = true;"));
        assert!(script("application/json", b"callback({\"a\": 1})"));
        assert!(script("text/plain", b"hello, world!"));
        assert!(script("text/plain", b"{ not json }"));
        assert!(script("text/html", b"<foo>"));
        // HTML/JavaScript polyglots begin with a one-line `<!--` comment.
        assert!(script("text/html", b"<!--/*--><html><body><script>\n// js\nwindow.x = true;\n//--></script>"));
        assert!(!script("text/html", b"<!-- c -->\n<html><body>"));
    }

    #[test]
    fn unknown_types_and_missing_type() {
        assert!(script("font/ttf", b"\0\x01\0\0"));
        assert!(script("application/blah", b"anything"));
        assert!(script("", b"{}"));
        assert!(!script("image/png", b"not an image"));
        assert!(run(404, "application/blah", false, Media::No, b"x"));
        assert!(run(404, "text/plain", false, Media::No, b"File not found"));
        assert!(!run(404, "text/plain", false, Media::No, b"<html><body>gone"));
        assert!(!run(404, "text/html", false, Media::No, b"gone"));
        assert!(!run(302, "application/json", false, Media::No, b"{}"));
        assert!(!run(404, "image/png", false, Media::No, b"gone"));
        // The draft's status step: an unlabelled error status is blocked.
        assert!(!run(404, "", false, Media::No, b"not found"));
        assert!(!run(404, "", true, Media::No, b"not found"));
        assert!(run(200, "", false, Media::No, b"not found"));
    }

    #[test]
    fn partial_responses_start_at_zero() {
        let mut h = HeaderMap::new();
        assert!(matches!(start(206, "image/png", &h, false, Media::No), Start::Block));
        h.insert(http::header::CONTENT_RANGE, "bytes 10-99/1010".parse().unwrap());
        assert!(matches!(start(206, "image/png", &h, false, Media::No), Start::Block));
        h.insert(http::header::CONTENT_RANGE, "bytes 0-99/1010".parse().unwrap());
        assert!(matches!(start(206, "image/png", &h, false, Media::No), Start::Sniff(_)));
        assert!(matches!(start(206, "image/png", &HeaderMap::new(), false, Media::Subsequent), Start::Allow));
    }

    /// The last step is the bounded JSON check: JSON is blocked, anything else passes (the draft
    /// would parse it as JavaScript; see the module comment), and a body past the bound is
    /// judged by the first bytes alone.
    /// Chrome 158's confirmation sniff for HTML after leading comments, as measured by loading each
    /// body as a cross-origin `<script>` of the given type: `false` loads (not blocked), `true` is
    /// blocked.
    #[test]
    fn comments_before_a_document_match_chrome() {
        let html = |body: &str| confirms_protected("text/html", body.as_bytes());
        // The nine cases of the review.
        assert!(html("<!--x-->\n<html>s"));
        assert!(html("<!--/*-->\n<html>s"));
        assert!(html("<!-- a\n b -->\n<html>s"));
        assert!(html("<!-- a\n b\n c -->\n<html>s"));
        assert!(html("<!-- a --> <!-- b -->\n<html>s"));
        assert!(html("<!-- a -->x\n<html>s"));
        assert!(!html("<!--/*--><html>s"));
        assert!(!html("<!--\n--><html>s"));
        assert!(!html("<!-- never closed\n<html>s"));
        // The one-line comment is not skipped as a line: Chrome loads it (pyro blocked it).
        assert!(!html("<!-- one line\n<html>s"));
        // `-->` ends the comment and the line it is on.
        assert!(!html("<!-- a --><html>s"));
        assert!(html("<!-- a -->\n<html>s"));
        assert!(html("<!-- a --> \n<html>s"));
        assert!(html("<!--\n-->\n<html>s"));
        assert!(!html("<!--\n--> <html>s"));
        assert!(!html("<!-- a\n--> <html>s"));
        assert!(html("<!-- a\n -->\n<html>s"));
        assert!(html("<!-- a\nb\n-->\n<html>s"));
        assert!(!html("<!-- a --> x <html>s"));
        assert!(!html("<!-- a --> <!-- b --><html>s"));
        assert!(html("<!-- a -->\n<!-- b -->\n<html>s"));
        assert!(!html("<!--"));
        assert!(!html("<!-- a -->"));
        assert!(!html("<!-- a --> var x=1;"));
        assert!(!html("<!--\n--> var x = 1;"));
        assert!(!html("<!-- a\n b -->\nwindow.x=1;"));
        // XML: `<?xml` is looked for at the start only, an HTML tag after the comments.
        let xml = |essence: &str, body: &str| confirms_protected(essence, body.as_bytes());
        assert!(!xml("text/xml", "<!--x-->\n<?xml version='1.0'?><a/>"));
        assert!(!xml("text/plain", "<!--x-->\n<?xml version=\"1.0\"?><a/>"));
        assert!(xml("text/xml", "<!--\n-->\n<a>s</a>"));
        assert!(!xml("text/xml", "<!--\n--><a>s</a>"));
        assert!(xml("text/xml", "<?xml version=\"1.0\"?><a/>"));
        assert!(xml("text/plain", "<?xml version=\"1.0\"?><a/>"));
        assert!(xml("application/json", "<!--x-->\n<html>s"));
        // JSON after a comment is no JSON start.
        assert!(!xml("text/plain", "<!-- a -->\n{\"a\":1}"));
        assert!(!xml("text/plain", "<!-- a\n b -->\n{\"a\":1}"));
    }

    /// Chrome's HTML signatures are prefixes, case-insensitive, with no terminator (measured, 158).
    #[test]
    fn html_signatures_are_prefixes() {
        let html = |body: &str| confirms_protected("text/html", body.as_bytes());
        for blocked in ["<abc>", "<pre>", "<bxx>", "<divx>", "<h1x>", "<scriptx>", "<html5>", "<a-b>", "<p-x>", "<a", "<A>", "<DIV>", "<!DOCTYPE HTML>", "<!DOCTYPE html", "<html", "<htmlx>", "<br/>", "<P>s"] {
            assert!(html(blocked), "{blocked}");
        }
        for loads in ["<h2>", "<!doctypehtml>", "<foo>s", "< a>", "<root/>"] {
            assert!(!html(loads), "{loads}");
        }
        // `<?xml` is case-sensitive in Chrome (`<?XML ` loads there); pyro blocks both (stricter).
        assert!(confirms_protected("text/html", b"<?xml?>"));
    }

    /// DELIBERATELY stricter than Chrome 158 (it loads each of these as a cross-origin script; pyro
    /// blocks them). None can be valid JavaScript, so no page loses anything, and each blocks a
    /// document type Chrome lets through a script. Do not loosen them when "matching Chrome"
    /// elsewhere in this sniff: it is a security decision, not an oversight.
    #[test]
    fn deliberately_stricter_than_chrome() {
        // A generic XML element under an XML type (Chrome only blocks the HTML signatures there).
        assert!(confirms_protected("text/xml", b"<root/>"));
        assert!(confirms_protected("text/xml", b"<foo>s"));
        // `<?xml` of any case, whatever the type (Chrome's is case-sensitive).
        assert!(confirms_protected("text/plain", b"<?XML ?><a/>"));
        // A doctype that is not HTML's, under an XML type.
        assert!(confirms_protected("application/xml", b"<!doctype x>"));
        // The same bodies are not blocked under a type with no XML claim, as in Chrome.
        assert!(!confirms_protected("text/html", b"<foo>s"));
        assert!(!confirms_protected("text/plain", b"<root/>"));
    }

    /// Anything not plainly HTML, XML or JSON under a protected type is let through to a script, as
    /// in Chrome 158 (it loads these): the draft's JavaScript-and-not-JSON step is not implemented.
    #[test]
    fn json_scalars_and_arrays_under_text_plain_load() {
        for body in [&b"\"secret\""[..], b"12345", b"[1,2,3]", b"true"] {
            assert!(script("text/plain", body), "{}", String::from_utf8_lossy(body));
        }
        let mut late = " ".repeat(1100).into_bytes();
        late.extend_from_slice(b"{\"a\":1}");
        assert!(script("text/plain", &late), "past the sniff window");
        // Hostile nesting is not parsed by anything: the texts that take JavaScriptCore's parser
        // exponential time and memory are decided on their first bytes.
        for hostile in ["[".repeat(60_000), "(a=[".repeat(5_000), format!("{}1{}=>0", "(a=".repeat(60_000), ")".repeat(60_000))] {
            assert!(script("text/plain", hostile.as_bytes()));
            assert!(script("application/octet-stream", hostile.as_bytes()));
        }
    }

    #[test]
    fn mpeg_audio_needs_two_frames() {
        // Two 128 kbps 44.1 kHz layer III frames (417 bytes each).
        let mut mp3 = vec![0u8; 834];
        mp3[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        mp3[417..421].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        assert!(sniffs_as_audio_video(&mp3));
        // One header alone, and UTF-16 script text behind a byte order mark, are not audio.
        assert!(!sniffs_as_audio_video(&mp3[..417]));
        assert!(!sniffs_as_audio_video(b"\xff\xfew\0i\0n\0d\0o\0w\0.\0x\0 \0=\0 \x001\0;\0"));
        assert!(sniffs_as_audio_video(&[0xff, 0xf1, 0x50, 0x80, 0, 0, 0, 0]));
    }

    #[test]
    fn media_requests() {
        let mp3 = b"ID3\x04\0\0";
        assert!(run(200, "", false, Media::Initial, mp3));
        assert!(!run(200, "", false, Media::No, mp3));
        assert!(!run(302, "", false, Media::Initial, mp3));
        assert!(!run(200, "", false, Media::Initial, b"not media"));
        assert!(!run(200, "", false, Media::Initial, &PNG));
    }
}
