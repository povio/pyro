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
//! The last step of the draft (the whole body is JavaScript and not JSON) needs a JavaScript
//! parser: the embedder installs one ([`set_js_parser`]; Pyro's is JavaScriptCore's parse-only
//! syntax check) and a response that reaches that step is held until its whole body is in.
//! The draft decodes the body with the requesting `<script charset>` as the fallback encoding,
//! which the net layer does not see: a body that is ASCII text in UTF-16, with no byte order mark
//! and no charset, counts as allowed. Without a parser installed the step is CORB's confirmation
//! sniff of the first [`SNIFF_LEN`] bytes instead (Chrome's "ORB v0.1"): a response declared HTML,
//! XML, JSON or `text/plain` is blocked when those bytes are an HTML or XML document or start a
//! JSON value, anything else is allowed.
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
//! The check is staged so the client buffers only until it can decide: [`start`] needs no body,
//! [`Gate::finish`] the first [`SNIFF_LEN`] decoded bytes, and only the responses left over (not
//! JavaScript, CSS, an image, media or protected by type) the whole body ([`Gate::finish_body`]).
//!
//! A media element's later range request (`Range: bytes=N-`, N > 0) is not sniffed again (the
//! bytes at an offset are not a container header) when the element's first request for that URL
//! was let through as media ([`remember_media`]); a range request for a URL not known as media
//! is checked like a first one, which a seek in a response the server serves whole passes.

use http::HeaderMap;

use crate::request::{is_javascript_mime, is_json_mime};

/// How many leading body bytes the sniffing stage looks at.
pub const SNIFF_LEN: usize = 1024;

/// The CDP/Chrome error text of a blocked response.
pub const BLOCKED: &str = "net::ERR_BLOCKED_BY_ORB";

/// The longest body the last step ("parses as JavaScript and not as JSON") parses. A response
/// reaches that step only when it is declared as something other than a script (HTML, JSON,
/// `text/plain`, an unknown type) and nothing earlier decided it, so a script that long under
/// such a label is not worth a parse the requesting network thread waits for. The client also
/// stops buffering at this size, instead of holding a whole large download. A longer body is
/// judged by its first [`SNIFF_LEN`] bytes alone, as CORB's confirmation sniff does: blocked when
/// plainly HTML, XML or JSON, else allowed.
pub const WHOLE_BODY_MAX: usize = 1024 * 1024;

/// Fetch "no-cors media request state" (the "N/A" one is the absence of a media element).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Media {
    /// Not a media element's request.
    No,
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
    charset: Option<String>,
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

/// Steps 1-6 of the opaque-response-safelist check: the response head alone. `essence` is the
/// lowercased essence of the extracted MIME type, empty when extracting it failed; `charset` its
/// `charset` parameter.
pub fn start(
    status: u16,
    essence: &str,
    charset: Option<&str>,
    headers: &HeaderMap,
    nosniff: bool,
    media: Media,
) -> Start {
    if !essence.is_empty() {
        // `text/css` is the one safelisted type that is never sniffed: a stylesheet may start with
        // anything a parser breaker does (the other two are checked for the breaker below).
        if essence == "text/css" {
            return Start::Allow;
        }
        if !safelisted(essence) {
            if NEVER_SNIFFED.binary_search(&essence).is_ok() {
                return Start::Block;
            }
            if status == 206 && blocklisted(essence) {
                return Start::Block;
            }
            if nosniff && (blocklisted(essence) || essence == "text/plain") {
                return Start::Block;
            }
        }
    }
    if media == Media::Subsequent {
        return Start::Allow;
    }
    // "Validate a partial response given 0": a 206 must start at byte 0 of the resource.
    if status == 206 && !content_range_starts_at_zero(headers) {
        return Start::Block;
    }
    Start::Sniff(Gate { status, essence: essence.to_owned(), charset: charset.map(str::to_owned), nosniff, media })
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
    /// caller remembers the URL ([`remember_media`]) for the element's range requests.
    AllowMedia,
    Block,
    /// Not decided by the first bytes: [`Gate::finish_body`] decides on the whole body.
    Body,
}

impl Gate {
    /// Steps 7-17: `bytes` are the first up to [`SNIFF_LEN`] decoded body bytes (fewer only when
    /// the body is shorter).
    pub fn finish(&self, bytes: &[u8]) -> Decision {
        let essence = self.essence.as_str();
        // A JSON parser breaker is a syntax error as a script and no image, media or stylesheet
        // (CORB blocked it whatever the type; the draft would let a JavaScript or SVG one through).
        if starts_with_parser_breaker(bytes) {
            return Decision::Block;
        }
        if safelisted(essence) {
            return Decision::Allow;
        }
        if sniffs_as_audio_video(bytes) {
            return if self.media == Media::Initial && (self.status == 200 || self.status == 206) {
                Decision::AllowMedia
            } else {
                Decision::Block
            };
        }
        if self.media != Media::No {
            return Decision::Block;
        }
        if sniffs_as_image(bytes) {
            return Decision::Allow;
        }
        // Made this late because images and media are sniffed whatever their type or `nosniff`.
        if self.nosniff {
            return Decision::Block;
        }
        let ok = (200..300).contains(&self.status);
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
        // The draft parses the whole body as JavaScript from here on.
        if JS_PARSER.get().is_some() {
            return Decision::Body;
        }
        if (blocklisted(essence) || essence == "text/plain") && confirms_protected(essence, bytes) {
            return Decision::Block;
        }
        Decision::Allow
    }

    /// "Determine if response is JavaScript and not JSON" over the whole decoded body: true lets
    /// the response through.
    pub fn finish_body(&self, body: &[u8]) -> bool {
        self.body_allowed(body, JS_PARSER.get().copied())
    }

    fn body_allowed(&self, body: &[u8], parse: Option<fn(&str) -> bool>) -> bool {
        if body.len() > WHOLE_BODY_MAX {
            let first = &body[..SNIFF_LEN.min(body.len())];
            let protected = blocklisted(&self.essence) || self.essence == "text/plain";
            return !(protected && confirms_protected(&self.essence, first));
        }
        if is_json(body) {
            return false;
        }
        let Some(parse) = parse else { return true };
        let byte_order_mark = body.starts_with(&[0xff, 0xfe]) || body.starts_with(&[0xfe, 0xff]) || body.starts_with(&[0xef, 0xbb, 0xbf]);
        // UTF-16 text without a byte order mark or a charset: the element's `charset` would say,
        // and it is not known here (see the module comment).
        if self.charset.is_none() && !byte_order_mark && looks_like_utf16(body) {
            return true;
        }
        parse(&crate::request::decode_text_first(body, &[self.charset.as_deref()]))
    }
}

/// The start of `body` is ASCII text in UTF-16 with no byte order mark (every other byte NUL, the
/// rest printable ASCII or white space), as a script or style sheet whose encoding only the
/// element that loads it names looks.
fn looks_like_utf16(body: &[u8]) -> bool {
    let head = &body[..body.len().min(64) & !1];
    let text = |b: &u8| matches!(*b, b'\t' | b'\n' | b'\r' | 0x20..=0x7e);
    head.len() >= 4
        && ((head.iter().skip(1).step_by(2).all(|&b| b == 0) && head.iter().step_by(2).all(text))
            || (head.iter().step_by(2).all(|&b| b == 0) && head.iter().skip(1).step_by(2).all(text)))
}

static JS_PARSER: std::sync::OnceLock<fn(&str) -> bool> = std::sync::OnceLock::new();

/// Installs the embedder's JavaScript parser: true when the text parses as a classic Script
/// (ParseText with the Script goal; nothing runs). It is called on the network thread, from the
/// last step of the check, and only for responses the earlier steps could not decide. Set once;
/// later calls are ignored.
pub fn set_js_parser(parse: fn(&str) -> bool) {
    let _ = JS_PARSER.set(parse);
}

/// "Parse JSON bytes to a JavaScript value" does not throw: UTF-8 decode (a byte order mark
/// dropped, invalid sequences replaced) and ECMA-404 syntax. A value nested deeper than 512
/// levels is not counted as JSON.
pub fn is_json(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(body));
    let mut p = Json { s: text.as_bytes(), i: 0 };
    p.ws();
    p.value(0) && {
        p.ws();
        p.i == p.s.len()
    }
}

struct Json<'a> {
    s: &'a [u8],
    i: usize,
}

impl Json<'_> {
    fn ws(&mut self) {
        while matches!(self.s.get(self.i).copied(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }
    fn eat(&mut self, lit: &[u8]) -> bool {
        let ok = self.s[self.i..].starts_with(lit);
        if ok {
            self.i += lit.len();
        }
        ok
    }
    fn value(&mut self, depth: u32) -> bool {
        if depth > 512 {
            return false;
        }
        match self.s.get(self.i).copied() {
            Some(b'{') => {
                self.i += 1;
                self.ws();
                if self.eat(b"}") {
                    return true;
                }
                loop {
                    self.ws();
                    if !self.string() {
                        return false;
                    }
                    self.ws();
                    if !self.eat(b":") {
                        return false;
                    }
                    self.ws();
                    if !self.value(depth + 1) {
                        return false;
                    }
                    self.ws();
                    if self.eat(b",") {
                        continue;
                    }
                    return self.eat(b"}");
                }
            }
            Some(b'[') => {
                self.i += 1;
                self.ws();
                if self.eat(b"]") {
                    return true;
                }
                loop {
                    self.ws();
                    if !self.value(depth + 1) {
                        return false;
                    }
                    self.ws();
                    if self.eat(b",") {
                        continue;
                    }
                    return self.eat(b"]");
                }
            }
            Some(b'"') => self.string(),
            Some(b't') => self.eat(b"true"),
            Some(b'f') => self.eat(b"false"),
            Some(b'n') => self.eat(b"null"),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => false,
        }
    }
    fn string(&mut self) -> bool {
        if !self.eat(b"\"") {
            return false;
        }
        while let Some(c) = self.s.get(self.i).copied() {
            self.i += 1;
            match c {
                b'"' => return true,
                0..=0x1f => return false,
                b'\\' => match self.s.get(self.i).copied() {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.i += 1,
                    Some(b'u') => {
                        if !self.s.get(self.i + 1..self.i + 5).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)) {
                            return false;
                        }
                        self.i += 5;
                    }
                    _ => return false,
                },
                _ => {}
            }
        }
        false
    }
    fn digits(&mut self) -> bool {
        let start = self.i;
        while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        self.i > start
    }
    fn number(&mut self) -> bool {
        self.eat(b"-");
        if !self.eat(b"0") && !self.digits() {
            return false;
        }
        if self.eat(b".") && !self.digits() {
            return false;
        }
        if matches!(self.s.get(self.i).copied(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.s.get(self.i).copied(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !self.digits() {
                return false;
            }
        }
        true
    }
}

/// URLs whose first response sniffed as media, newest last: a media element's later range
/// requests to one of them are "subsequent" (the draft asks for this to be verified by a
/// trustworthy process; here by this process's own record, never by a request header alone).
static MEDIA: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The most URLs kept by [`remember_media`].
const MEDIA_KEPT: usize = 64;

pub fn remember_media(url: &str) {
    let mut kept = MEDIA.lock().unwrap_or_else(|e| e.into_inner());
    if !kept.iter().any(|u| u == url) {
        if kept.len() >= MEDIA_KEPT {
            kept.remove(0);
        }
        kept.push(url.to_owned());
    }
}

pub fn media_verified(url: &str) -> bool {
    MEDIA.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|u| u == url)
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

/// CORB's confirmation sniff: do the first bytes of a response declared `essence` show it is
/// the HTML, XML or JSON the type says?
fn confirms_protected(essence: &str, bytes: &[u8]) -> bool {
    let mut t = trimmed(bytes);
    // `<!--` also starts a one-line comment of a script, and a few scripts are valid HTML too
    // (`<!--/*--><html>...<script>...//--></script>`): skip just that line, then look again.
    if t.starts_with(b"<!--") {
        t = trimmed(t.iter().position(|&b| b == b'\n' || b == b'\r').map_or(&[][..], |i| &t[i..]));
    }
    match t.first() {
        Some(b'<') => {
            // A document declared XML starts with any element; one declared HTML or text only
            // when it starts like HTML or an XML declaration.
            (is_xml(essence) && t.len() > 1 && (t[1].is_ascii_alphabetic() || matches!(t[1], b'?' | b'!')))
                || starts_like_html_or_xml(t)
        }
        Some(b'{') => is_json_mime(essence) || starts_json_object(t),
        Some(b'[') => is_json_mime(essence),
        _ => false,
    }
}

/// `<?xml`, `<!doctype html` or an HTML tag (MIME Sniffing's "text/html" patterns), ASCII
/// case-insensitively, followed by a space, `/` or `>`.
fn starts_like_html_or_xml(t: &[u8]) -> bool {
    let rest = &t[1..];
    let lower: Vec<u8> = rest.iter().take(16).map(u8::to_ascii_lowercase).collect();
    if lower.starts_with(b"?xml") || lower.starts_with(b"!doctype html") {
        return true;
    }
    const TAGS: &[&[u8]] = &[
        b"html", b"head", b"script", b"iframe", b"h1", b"div", b"font", b"table", b"a", b"style", b"title", b"b", b"body",
        b"br", b"p",
    ];
    TAGS.iter().any(|tag| {
        lower.starts_with(tag) && matches!(lower.get(tag.len()).copied(), Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0c | b'>' | b'/'))
    })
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
        match start(status, essence, None, &HeaderMap::new(), nosniff, media) {
            Start::Allow => true,
            Start::Block => false,
            Start::Sniff(gate) => match gate.finish(body) {
                Decision::Block => false,
                Decision::Body => gate.finish_body(body),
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
        assert!(matches!(start(206, "image/png", None, &h, false, Media::No), Start::Block));
        h.insert(http::header::CONTENT_RANGE, "bytes 10-99/1010".parse().unwrap());
        assert!(matches!(start(206, "image/png", None, &h, false, Media::No, false), Start::Block));
        h.insert(http::header::CONTENT_RANGE, "bytes 0-99/1010".parse().unwrap());
        assert!(matches!(start(206, "image/png", None, &h, false, Media::No, false), Start::Sniff(_)));
        assert!(matches!(start(206, "image/png", None, &HeaderMap::new(), false, Media::Subsequent), Start::Allow));
    }

    #[test]
    fn the_javascript_step() {
        let gate = |charset: Option<&str>| Gate { status: 200, essence: "text/plain".into(), charset: charset.map(str::to_owned), nosniff: false, media: Media::No };
        let braces = |s: &str| s.matches('{').count() == s.matches('}').count() && !s.contains("hello");
        // JSON is never JavaScript here; a parser decides the rest.
        assert!(!gate(None).body_allowed(b"{}\n", Some(braces)));
        assert!(!gate(None).body_allowed(b"{\"a\": [1, 2]}", Some(braces)));
        assert!(gate(None).body_allowed(b"var x = {};", Some(braces)));
        assert!(!gate(None).body_allowed(b"hello, world!", Some(braces)));
        // UTF-16 behind a byte order mark, or named by the charset, is decoded first.
        let utf16: Vec<u8> = [0xff, 0xfe].into_iter().chain("var x;".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert!(gate(None).body_allowed(&utf16, Some(braces)));
        assert!(gate(Some("utf-16")).body_allowed(&utf16[2..], Some(braces)));
        // No charset and no byte order mark but ASCII in UTF-16: the element's charset is not
        // known: allowed. Binary data with NULs (a font) is not that.
        assert!(gate(None).body_allowed(&utf16[2..], Some(|_| false)));
        assert!(!gate(None).body_allowed(&[0, 1, 0, 0, 0, 0x0e, 0, 0x80, 0, 3, 0, 0x60], Some(|_| false)));
        assert!(gate(None).body_allowed("x = 1;".encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>().as_slice(), Some(|_| false)));
        // Without a parser everything that is not JSON passes this step.
        assert!(gate(None).body_allowed(b"hello, world!", None));
        // Too long to parse: the first bytes decide, as CORB's confirmation sniff does.
        let long = |head: &str| {
            let mut body = head.as_bytes().to_vec();
            body.resize(body.len() + WHOLE_BODY_MAX, b' ');
            body
        };
        assert!(!gate(None).body_allowed(&long("{\"a\": 1}"), Some(|_| true)));
        assert!(!gate(None).body_allowed(&long("<!DOCTYPE html><title>"), Some(|_| true)));
        assert!(gate(None).body_allowed(&long("var x = 1;"), Some(|_| false)));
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
