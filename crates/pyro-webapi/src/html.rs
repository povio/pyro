//! HTML element interfaces, attribute reflection and document helpers.

use ::url::quirks;
use std::rc::Rc;

use pyro_dom::events::TargetKey;
use pyro_dom::forms::{parse_html_int, InputType};
use pyro_dom::{Dom, NodeId};
use pyro_js::{Args, ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Scope, Value};

use crate::collections::{self, CollectionKind};
use crate::event::{EventCore, EventInterface};
use crate::node::{node_value, wrap_node, Element, NodeData};
use crate::page::PageDom;
use crate::util::*;

macro_rules! reflect_str {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| {
                let dom = n.page().dom.borrow();
                if let Some(u) = dom.get_attribute_wtf16(n.id, $attr).js()? {
                    return Ok(s.string_utf16(u));
                }
                Ok(s.string(dom.get_attribute(n.id, $attr).js()?.unwrap_or("")))
            },
            |_s, n, v| match DomText::from_value(v)? {
                DomText::Utf8(arg0) => n.page().dom.borrow_mut().set_attribute(n.id, $attr, &arg0).js(),
                DomText::Wtf16(u) => n.page().dom.borrow_mut().set_attribute_wtf16(n.id, $attr, &u).js(),
            },
        );
    };
}

macro_rules! reflect_usv {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| {
                let dom = n.page().dom.borrow();
                Ok(s.string(dom.get_attribute(n.id, $attr).js()?.unwrap_or("")))
            },
            |_s, n, v| {
                let arg0 = dom_string(v)?;
                n.page().dom.borrow_mut().set_attribute(n.id, $attr, &arg0).js()
            },
        );
    };
}

macro_rules! reflect_bool {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.boolean(n.page().dom.borrow().has_attribute(n.id, $attr).js()?)),
            |_s, n, v| {
                n.page().dom.borrow_mut().toggle_attribute(n.id, $attr, Some(v.to_bool())).js()?;
                crate::input::blur_if_focus_disabled(n.page(), n.id, $attr);
                Ok(())
            },
        );
    };
}

/// A USVString attribute reflecting a URL. The getter is pure (it reads the
/// attribute and the document's base URL): `a.href` and `link.href` are read
/// in loops (Vite's preload helper compares every `<link>`'s `href` with each
/// module it preloads).
macro_rules! reflect_url {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.pure_accessor_typed($prop, pyro_js::GetterResult::String, reflect_url!(@get $attr), reflect_url!(@set $attr));
    };
    (@get $attr:literal) => {
        |s, n| {
            let dom = n.page().dom.borrow();
            let Some(v) = dom.get_attribute(n.id, $attr).js()? else { return Ok(s.string("")) };
            Ok(s.string(&resolve_reflected_url(n.page(), &dom, n.id, v)))
        }
    };
    (@set $attr:literal) => {
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, $attr, &arg0).js()
        }
    };
}

/// A DOMString attribute with `[LegacyNullToEmptyString]`.
macro_rules! reflect_str_nn {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| {
                let dom = n.page().dom.borrow();
                if let Some(u) = dom.get_attribute_wtf16(n.id, $attr).js()? {
                    return Ok(s.string_utf16(u));
                }
                Ok(s.string(dom.get_attribute(n.id, $attr).js()?.unwrap_or("")))
            },
            |_s, n, v| match DomText::null_to_empty(v)? {
                DomText::Utf8(arg0) => n.page().dom.borrow_mut().set_attribute(n.id, $attr, &arg0).js(),
                DomText::Wtf16(u) => n.page().dom.borrow_mut().set_attribute_wtf16(n.id, $attr, &u).js(),
            },
        );
    };
}

/// `long`: parsed with the rules for parsing integers, `$default` when absent,
/// unparseable or out of range.
macro_rules! reflect_long {
    ($def:expr, $prop:literal, $attr:literal, $default:expr) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.number(int_attr(n, $attr, i32::MIN as i64, $default)?)),
            |_s, n, v| set_attr(n, $attr, &to_i32(v)?.to_string()),
        );
    };
}

/// `long` limited to only non-negative numbers (default -1).
macro_rules! reflect_limited_long {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.number(int_attr(n, $attr, 0, -1)?)),
            |_s, n, v| {
                let x = to_i32(v)?;
                if x < 0 {
                    return Err(index_size_error($prop));
                }
                set_attr(n, $attr, &x.to_string())
            },
        );
    };
}

/// `unsigned long`: values above 2147483647 read and write as `$default`.
macro_rules! reflect_ulong {
    ($def:expr, $prop:literal, $attr:literal, $default:expr) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.number(int_attr(n, $attr, 0, $default)?)),
            |_s, n, v| set_ulong(n, $attr, to_u32(v)?, $default),
        );
    };
}

/// `unsigned long` limited to only positive numbers: setting 0 throws.
macro_rules! reflect_positive_ulong {
    ($def:expr, $prop:literal, $attr:literal, $default:expr) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.number(int_attr(n, $attr, 1, $default)?)),
            |_s, n, v| {
                let x = to_u32(v)?;
                if x == 0 {
                    return Err(index_size_error($prop));
                }
                set_ulong(n, $attr, x, $default)
            },
        );
    };
}

/// `unsigned long` limited to only positive numbers with fallback: setting 0
/// writes `$default`.
macro_rules! reflect_positive_ulong_fallback {
    ($def:expr, $prop:literal, $attr:literal, $default:expr) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.number(int_attr(n, $attr, 1, $default)?)),
            |_s, n, v| {
                let x = to_u32(v)?;
                set_ulong(n, $attr, if x == 0 { $default } else { x }, $default)
            },
        );
    };
}

/// `unsigned long` clamped to the range `[$min, $max]`.
macro_rules! reflect_clamped_ulong {
    ($def:expr, $prop:literal, $attr:literal, $default:expr, $min:expr, $max:expr) => {
        $def.accessor(
            $prop,
            |s, n| {
                let v = parsed_attr(n, $attr, parse_html_int)?.filter(|&v| v >= 0);
                Ok(s.number(v.map_or($default as f64, |v| v.clamp($min, $max) as f64)))
            },
            |_s, n, v| set_ulong(n, $attr, to_u32(v)?, $default),
        );
    };
}

/// `double` limited to only positive numbers: setting a non-positive value
/// is ignored.
macro_rules! reflect_positive_double {
    ($def:expr, $prop:literal, $attr:literal, $default:expr) => {
        $def.accessor(
            $prop,
            |s, n| Ok(s.number(parsed_attr(n, $attr, parse_html_float)?.filter(|&v| v > 0.0).unwrap_or($default))),
            |s, n, v| set_double(s, n, $attr, v, true),
        );
    };
}

/// An enumerated attribute limited to only known values; the content attribute
/// keeps whatever string was set.
macro_rules! reflect_enum {
    ($def:expr, $prop:literal, $attr:literal, $table:expr) => {
        $def.accessor(
            $prop,
            |s, n| {
                let dom = n.page().dom.borrow();
                Ok(s.string($table.state(dom.get_attribute(n.id, $attr).js()?)))
            },
            |_s, n, v| set_attr(n, $attr, &dom_string(v)?),
        );
    };
}

/// A nullable CORS settings attribute: null when absent, null removes it.
macro_rules! reflect_cors {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| {
                let dom = n.page().dom.borrow();
                Ok(dom.get_attribute(n.id, $attr).js()?.map_or(s.null(), |v| s.string(CORS.state(Some(v)))))
            },
            |_s, n, v| {
                if v.is_nullish() {
                    n.page().dom.borrow_mut().remove_attribute(n.id, $attr).js()?;
                    return Ok(());
                }
                set_attr(n, $attr, &dom_string(v)?)
            },
        );
    };
}

/// A DOMTokenList attribute with `[PutForwards=value]`: assignment sets the
/// list's `value` (an observable `[[Set]]` on the list object).
macro_rules! reflect_tokens {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.put_forwards($prop, |s, n| Ok(collections::token_list(s, n.page(), n.id, $attr)?.value()), "value");
    };
}

/// `formAction`-style URL: the document URL when absent or empty.
macro_rules! reflect_action {
    ($def:expr, $prop:literal, $attr:literal) => {
        $def.accessor(
            $prop,
            |s, n| {
                let dom = n.page().dom.borrow();
                let doc = dom.node_document(n.id).js()?;
                Ok(s.string(&match dom.get_attribute(n.id, $attr).js()? {
                    Some(a) if !a.is_empty() => resolve_url(&dom, n.id, a),
                    _ => dom.document_data(doc).js()?.url.to_string(),
                }))
            },
            |_s, n, v| set_attr(n, $attr, &dom_string(v)?),
        );
    };
}

/// `getSVGDocument()` of an iframe, embed or object: the element's content
/// document when it is an SVG document (`image/svg+xml`), else null; null for
/// a cross-origin document, which the content document already is.
fn svg_document<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let document = match n.page().frame_document_value(s, n.id)? {
        Some(document) => document,
        None => node_value(s, n.page(), n.page().frame_document(n.id))?,
    };
    // The document's content type from the DOM: a script-overridden `contentType` property
    // does not decide it.
    let svg = s.unwrap::<crate::node::Node>(document).is_some_and(|d| {
        d.page().dom.borrow().document_data(d.id).is_ok_and(|data| &*data.content_type == "image/svg+xml")
    });
    if svg {
        Ok(document)
    } else {
        Ok(s.null())
    }
}

macro_rules! simple_class {
    ($name:ident, $js:literal, $parent:ty) => {
        simple_class!($name, $js, $parent, |_def| {});
    };
    ($name:ident, $js:literal, $parent:ty, $body:expr) => {
        pub struct $name;
        impl JsClass for $name {
            const NAME: &'static str = $js;
            type Data = NodeData;
            type Parent = $parent;
            fn define(def: &mut ClassDef<Self>) {
                // HTML element interfaces are `[HTMLConstructor]`: constructible by a customized
                // built-in element's class (`class extends HTMLButtonElement`).
                if $js.starts_with("HTML") {
                    def.constructor(0, |s, nt, _a| crate::custom::construct_html_element(s, nt, $js));
                }
                let f: fn(&mut ClassDef<Self>) = $body;
                f(def);
            }
        }
    };
}

/// Resolves a URL attribute against the node document's inherited base or URL,
/// encoding the query in the document's encoding ("encoding-parse a URL").
pub fn resolve_url(dom: &Dom, node: NodeId, value: &str) -> String {
    let base = dom.node_document(node).ok().and_then(|d| dom.document_base_url(d).ok());
    let parsed = base.and_then(|b| pyro_net::Url::parse(b).ok());
    resolve_against(parsed.as_ref(), value, document_output_encoding(dom, node))
}

/// `resolve_url` with a UTF-8 query, for APIs specified to ignore the document
/// encoding (`fetch`).
pub fn resolve_url_utf8(dom: &Dom, node: NodeId, value: &str) -> String {
    let base = dom.node_document(node).ok().and_then(|d| dom.document_base_url(d).ok());
    let parsed = base.and_then(|b| pyro_net::Url::parse(b).ok());
    resolve_against(parsed.as_ref(), value, encoding_rs::UTF_8)
}

/// The output encoding of `node`'s document: UTF-8 stands in for UTF-16 and
/// `replacement` (Encoding "get an output encoding").
pub(crate) fn document_output_encoding(dom: &Dom, node: NodeId) -> &'static encoding_rs::Encoding {
    dom.node_document(node)
        .ok()
        .and_then(|d| dom.document_data(d).ok())
        .filter(|d| d.charset != "UTF-8")
        .and_then(|d| encoding_rs::Encoding::for_label(d.charset.as_bytes()))
        .map_or(encoding_rs::UTF_8, |e| e.output_encoding())
}

fn resolve_against(base: Option<&pyro_net::Url>, value: &str, enc: &'static encoding_rs::Encoding) -> String {
    let Some(b) = base else { return value.to_owned() };
    let joined = if enc == encoding_rs::UTF_8 {
        b.join(value)
    } else {
        // The query percent-encode set keeps `%`, so the escaped reference
        // for an unmappable character survives the parser untouched.
        let encode: &dyn Fn(&str) -> std::borrow::Cow<'_, [u8]> =
            &|q| std::borrow::Cow::Owned(crate::encoding::encode_with_ncr(enc, q, "%26%23", "%3B"));
        pyro_net::Url::options().base_url(Some(b)).encoding_override(Some(encode)).parse(value)
    };
    joined.map(String::from).unwrap_or_else(|_| value.to_owned())
}

/// `value` resolved against `base` when that is a concatenation: `base` is an
/// http(s) URL and `value` a path-absolute reference, or `base`'s own origin
/// followed by one, whose path holds only characters the URL parser keeps as
/// they are (no percent-encoding, no query or fragment, no backslash) and no
/// `.` or `..` segment. The parser returns the same string for these
/// (`simple_paths_resolve_as_the_parser_does`); `None` sends the rest to it.
fn resolve_simple(base: &pyro_net::Url, value: &str) -> Option<String> {
    if !matches!(base.scheme(), "http" | "https") {
        return None;
    }
    let origin = &base[..url::Position::BeforePath];
    let (path, absolute) = match value.strip_prefix(origin) {
        Some(rest) => (rest, true),
        None => (value, false),
    };
    let rest = path.strip_prefix('/')?;
    if rest.starts_with('/') {
        return None;
    }
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b);
    if !rest.bytes().all(plain) || rest.split('/').any(|seg| seg == "." || seg == "..") {
        return None;
    }
    if absolute {
        return Some(value.to_owned());
    }
    let mut out = String::with_capacity(origin.len() + path.len());
    out.push_str(origin);
    out.push_str(path);
    Some(out)
}

/// One bounded entry, with no node or JavaScript references. The actual base
/// string is the key: document URL/base setters do not increment DOM version,
/// and a retained wrapper can be adopted into a different owner document.
pub(crate) struct ReflectedUrlBase {
    source: String,
    parsed: Option<pyro_net::Url>,
}

fn resolve_reflected_url(page: &PageDom, dom: &Dom, node: NodeId, value: &str) -> String {
    const MAX_BASE_BYTES: usize = 4096;
    let Some(base) = dom.node_document(node).ok().and_then(|d| dom.document_base_url(d).ok()) else {
        return value.to_owned();
    };
    if page.is_disposed() || base.len() > MAX_BASE_BYTES {
        return resolve_url(dom, node, value);
    }
    let mut cache = page.reflected_url_base.borrow_mut();
    if cache.as_ref().is_none_or(|entry| entry.source != base) {
        let parsed = pyro_net::Url::parse(base).ok();
        // Canonicalization can expand non-ASCII input. Oversized bases remain
        // fully supported, but neither source nor parsed strings are retained.
        if parsed.as_ref().is_some_and(|url| url.as_str().len() > MAX_BASE_BYTES) {
            return resolve_against(parsed.as_ref(), value, document_output_encoding(dom, node));
        }
        *cache = Some(ReflectedUrlBase { source: base.to_owned(), parsed });
    }
    let parsed = cache.as_ref().and_then(|entry| entry.parsed.as_ref());
    if let Some(url) = parsed.and_then(|b| resolve_simple(b, value)) {
        return url;
    }
    resolve_against(parsed, value, document_output_encoding(dom, node))
}

// ----- attribute reflection helpers -------------------------------------------

/// Keywords in canonical case, plus the states for a missing attribute and for
/// a value that matches no keyword (`""` where the state has no keyword).
struct EnumAttr {
    keywords: &'static [&'static str],
    missing: &'static str,
    invalid: &'static str,
}

impl EnumAttr {
    fn state(&self, value: Option<&str>) -> &'static str {
        let Some(value) = value else { return self.missing };
        self.keywords.iter().find(|k| k.eq_ignore_ascii_case(value)).copied().unwrap_or(self.invalid)
    }
}

const DIR: EnumAttr = EnumAttr { keywords: &["ltr", "rtl", "auto"], missing: "", invalid: "" };
const CORS: EnumAttr = EnumAttr { keywords: &["anonymous", "use-credentials"], missing: "", invalid: "anonymous" };
const REFERRER_POLICY: EnumAttr = EnumAttr {
    keywords: &[
        "",
        "no-referrer",
        "no-referrer-when-downgrade",
        "same-origin",
        "origin",
        "strict-origin",
        "origin-when-cross-origin",
        "strict-origin-when-cross-origin",
        "unsafe-url",
    ],
    missing: "",
    invalid: "",
};
const LOADING: EnumAttr = EnumAttr { keywords: &["lazy", "eager"], missing: "eager", invalid: "eager" };
/// HTML fetch priority attribute (`<img>`, `<link>`, `<script>`).
const FETCH_PRIORITY: EnumAttr = EnumAttr { keywords: &["high", "low", "auto"], missing: "auto", invalid: "auto" };
const DECODING: EnumAttr = EnumAttr { keywords: &["async", "sync", "auto"], missing: "auto", invalid: "auto" };
const INPUT_MODE: EnumAttr = EnumAttr {
    keywords: &["none", "text", "tel", "url", "email", "numeric", "decimal", "search"],
    missing: "",
    invalid: "",
};
/// `virtualkeyboardpolicy` (Virtual Keyboard API, ElementContentEditable): limited to known values, no default.
const VIRTUAL_KEYBOARD_POLICY: EnumAttr = EnumAttr { keywords: &["auto", "manual"], missing: "", invalid: "" };
const ENTER_KEY_HINT: EnumAttr =
    EnumAttr { keywords: &["enter", "done", "go", "next", "previous", "search", "send"], missing: "", invalid: "" };
const ENCTYPE_KEYWORDS: &[&str] = &["application/x-www-form-urlencoded", "multipart/form-data", "text/plain"];
const FORM_ENCTYPE: EnumAttr = EnumAttr {
    keywords: ENCTYPE_KEYWORDS,
    missing: "application/x-www-form-urlencoded",
    invalid: "application/x-www-form-urlencoded",
};
/// The submitter override has no missing value default: it defers to the form.
const FORM_ENCTYPE_OVERRIDE: EnumAttr =
    EnumAttr { keywords: ENCTYPE_KEYWORDS, missing: "", invalid: "application/x-www-form-urlencoded" };
const METHOD_KEYWORDS: &[&str] = &["get", "post", "dialog"];
const FORM_METHOD: EnumAttr = EnumAttr { keywords: METHOD_KEYWORDS, missing: "get", invalid: "get" };
const FORM_METHOD_OVERRIDE: EnumAttr = EnumAttr { keywords: METHOD_KEYWORDS, missing: "", invalid: "get" };
const COLOR_SPACE: EnumAttr =
    EnumAttr { keywords: &["limited-srgb", "display-p3"], missing: "limited-srgb", invalid: "limited-srgb" };
const FORM_AUTOCOMPLETE: EnumAttr = EnumAttr { keywords: &["on", "off"], missing: "on", invalid: "on" };
const CELL_SCOPE: EnumAttr = EnumAttr { keywords: &["row", "col", "rowgroup", "colgroup"], missing: "", invalid: "" };
const CAPTURE: EnumAttr = EnumAttr { keywords: &["user", "environment"], missing: "", invalid: "" };
const LINK_AS: EnumAttr = EnumAttr {
    keywords: &[
        "fetch",
        "audio",
        "document",
        "embed",
        "font",
        "image",
        "json",
        "manifest",
        "object",
        "report",
        "script",
        "sharedworker",
        "style",
        "text",
        "track",
        "video",
        "worker",
        "xslt",
    ],
    missing: "",
    invalid: "",
};
/// HTML-in-Canvas `canvas.content`: whether the children are fallback content or drawable.
const CANVAS_CONTENT: EnumAttr = EnumAttr { keywords: &["fallback", "drawable"], missing: "fallback", invalid: "fallback" };
const TRACK_KIND: EnumAttr = EnumAttr {
    keywords: &["subtitles", "captions", "descriptions", "chapters", "metadata"],
    missing: "subtitles",
    invalid: "metadata",
};
const MARQUEE_BEHAVIOR: EnumAttr =
    EnumAttr { keywords: &["scroll", "slide", "alternate"], missing: "scroll", invalid: "scroll" };
const MARQUEE_DIRECTION: EnumAttr =
    EnumAttr { keywords: &["up", "right", "down", "left"], missing: "left", invalid: "left" };

/// Largest value a reflected `unsigned long` reads or writes.
const MAX_REFLECTED_INT: i64 = i32::MAX as i64;

fn skip_html_whitespace(input: &str) -> &str {
    input.trim_start_matches([' ', '\t', '\n', '\x0c', '\r'])
}

/// HTML "rules for parsing floating-point number values"; trailing garbage is
/// ignored and values too large for a double fail.
fn parse_html_float(input: &str) -> Option<f64> {
    let text = skip_html_whitespace(input);
    let bytes = text.as_bytes();
    let digit_at = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let digits_from = |mut i: usize| {
        while digit_at(i) {
            i += 1;
        }
        i
    };
    let start = usize::from(matches!(bytes.first(), Some(b'-' | b'+')));
    let mut end = digits_from(start);
    if end == start && !(bytes.get(end) == Some(&b'.') && digit_at(end + 1)) {
        return None;
    }
    if bytes.get(end) == Some(&b'.') {
        end = digits_from(end + 1);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'-' | b'+')));
        if digit_at(sign) {
            end = digits_from(sign);
        }
    }
    let value = text[..end].parse::<f64>().ok().filter(|v| v.is_finite())?;
    Some(if value == 0.0 { 0.0 } else { value })
}

fn parsed_attr<T>(n: &NodeData, attr: &str, parse: fn(&str) -> Option<T>) -> JsResult<Option<T>> {
    Ok(n.page().dom.borrow().get_attribute(n.id, attr).js()?.and_then(parse))
}

/// Whether `n` is an `<input>` in the Image Button state (`type=image`, ASCII case-insensitive).
fn is_image_input(n: &NodeData) -> bool {
    n.page().dom.borrow().get_attribute(n.id, "type").ok().flatten().is_some_and(|t| t.eq_ignore_ascii_case("image"))
}

fn img_position(n: &NodeData) -> (i32, i32) {
    let page = n.page();
    if !page.dom.borrow().is_connected(n.id).unwrap_or(false) {
        return (0, 0);
    }
    crate::animation_events::layout_flush(page, n.id);
    page.layout().image_position(&page.dom.borrow(), n.id)
}

/// An integer attribute in `min..=2147483647`, else `default`.
/// `img.width` (`width`) or `img.height`: see the accessors.
fn img_dimension(n: &NodeData, width: bool) -> JsResult<f64> {
    let page = n.page();
    // pyro: a source in the list of available images has its size at once (`image_complete`).
    page.image_complete(n.id);
    let connected = page.dom.borrow().is_connected(n.id).unwrap_or(false);
    if connected {
        crate::animation_events::layout_flush(page, n.id);
        let rendered = page.layout().rendered_content_size(&page.dom.borrow(), n.id);
        if let Some((w, h)) = rendered {
            return Ok((if width { w } else { h }).trunc());
        }
    }
    let attr = int_attr(n, if width { "width" } else { "height" }, 0, -1.0)?;
    if attr >= 0.0 {
        return Ok(attr);
    }
    // Without a source (its `src` removed, no `srcset`) the image has none: 0 at once.
    let dom = page.dom.borrow();
    let sourceless = dom.get_attribute(n.id, "src").ok().flatten().is_none()
        && dom.get_attribute(n.id, "srcset").ok().flatten().is_none()
        && dom.parent(n.id).ok().flatten().and_then(|p| dom.element(p).ok()).is_none_or(|p| &*p.name.local != "picture");
    if sourceless {
        return Ok(0.0);
    }
    let natural = dom.reported_natural_size(n.id);
    Ok(natural.map_or(0.0, |(w, h)| (if width { w } else { h }).trunc()))
}

/// A canvas dimension attribute's value: HTML's rules for parsing non-negative integers (`100px`
/// is 100), the reflected `unsigned long`'s range, else `default`. One rule for `canvas.width`, the
/// bitmap (`canvas::canvas_size`) and layout (blitz-dom `parse_non_negative_integer`).
pub(crate) fn canvas_dimension(value: Option<&str>, default: u32) -> u32 {
    value
        .and_then(parse_html_int)
        .filter(|v| (0..=MAX_REFLECTED_INT).contains(v))
        .map_or(default, |v| v as u32)
}

fn int_attr(n: &NodeData, attr: &str, min: i64, default: impl Into<f64>) -> JsResult<f64> {
    let value = parsed_attr(n, attr, parse_html_int)?.filter(|v| (min..=MAX_REFLECTED_INT).contains(v));
    Ok(value.map_or_else(|| default.into(), |v| v as f64))
}

fn set_attr(n: &NodeData, attr: &str, value: &str) -> JsResult<()> {
    n.page().dom.borrow_mut().set_attribute(n.id, attr, value).js()
}

/// The element a legacy factory function (`new Image()`) creates: an HTML
/// element `local_name` of the realm's current document, before its wrapper.
fn create_factory_element(s: &Scope<'_>, local_name: &str) -> JsResult<(Rc<PageDom>, NodeId)> {
    let page = crate::target::page_of(s)?;
    let doc = page.document();
    let el = page.dom.borrow_mut().create_element(doc, local_name).js()?;
    Ok((page, el))
}

fn set_ulong(n: &NodeData, attr: &str, value: u32, default: u32) -> JsResult<()> {
    let value = if value as i64 > MAX_REFLECTED_INT { default } else { value };
    set_attr(n, attr, &value.to_string())
}

/// A WebIDL `double` write: non-finite values throw a TypeError.
fn set_double<'s>(s: &Scope<'s>, n: &NodeData, attr: &str, v: Value<'s>, positive: bool) -> JsResult<()> {
    let x = v.to_number()?;
    if !x.is_finite() {
        return Err(JsError::Type("The provided double value is non-finite.".into()));
    }
    if positive && x <= 0.0 {
        return Ok(());
    }
    // The JS number serialization is the "best representation" the spec asks for.
    set_attr(n, attr, &s.number(x).to_string()?)
}

fn index_size_error(prop: &str) -> JsError {
    JsError::dom("IndexSizeError", format!("The value provided for '{prop}' is out of range."))
}

/// `<meter>` values with the ordering constraints of HTML §4.10.14.
fn meter_value(n: &NodeData, which: &str) -> JsResult<f64> {
    let attr = |name| parsed_attr(n, name, parse_html_float);
    let min = attr("min")?.unwrap_or(0.0);
    let max = attr("max")?.unwrap_or(1.0).max(min);
    Ok(match which {
        "min" => min,
        "max" => max,
        "value" => attr("value")?.unwrap_or(0.0).clamp(min, max),
        "low" => attr("low")?.unwrap_or(min).clamp(min, max),
        "high" => {
            let low = attr("low")?.unwrap_or(min).clamp(min, max);
            attr("high")?.unwrap_or(max).clamp(low, max)
        }
        _ => attr("optimum")?.unwrap_or((min + max) / 2.0).clamp(min, max),
    })
}

/// The Document color attributes and `dir` (HTML §3.1.3, obsolete features).
pub(crate) fn define_document_reflection(def: &mut ClassDef<crate::node::Document>) {
    fn body_attr(n: &NodeData, attr: &str) -> JsResult<String> {
        let dom = n.page().dom.borrow();
        let Some(body) = dom.body(n.id).js()?.filter(|&b| is_html(&dom, b, &["body"])) else {
            return Ok(String::new());
        };
        Ok(dom.get_attribute(body, attr).js()?.unwrap_or("").to_owned())
    }
    fn set_body_attr(n: &NodeData, attr: &str, value: &str) -> JsResult<()> {
        let mut dom = n.page().dom.borrow_mut();
        let body = dom.body(n.id).js()?.filter(|&b| is_html(&dom, b, &["body"]));
        match body {
            Some(body) => dom.set_attribute(body, attr, value).js(),
            None => Ok(()),
        }
    }
    macro_rules! color {
        ($prop:literal, $attr:literal) => {
            def.accessor(
                $prop,
                |s, n| Ok(s.string(&body_attr(n, $attr)?)),
                |_s, n, v| set_body_attr(n, $attr, &null_to_empty(v)?),
            );
        };
    }
    color!("fgColor", "text");
    color!("linkColor", "link");
    color!("vlinkColor", "vlink");
    color!("alinkColor", "alink");
    color!("bgColor", "bgcolor");
    def.accessor(
        "dir",
        |s, n| {
            let dom = n.page().dom.borrow();
            let root = dom.document_element(n.id).js()?.filter(|&r| is_html(&dom, r, &["html"]));
            let value = root.map(|r| dom.get_attribute(r, "dir")).transpose().js()?.flatten();
            Ok(s.string(DIR.state(value)))
        },
        |_s, n, v| {
            let value = dom_string(v)?;
            let mut dom = n.page().dom.borrow_mut();
            let root = dom.document_element(n.id).js()?.filter(|&r| is_html(&dom, r, &["html"]));
            match root {
                Some(root) => dom.set_attribute(root, "dir", &value).js(),
                None => Ok(()),
            }
        },
    );
}

// ----- class selection --------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ElClass {
    Html,
    Head,
    Body,
    Title,
    Meta,
    Link,
    Style,
    Script,
    Div,
    Span,
    Paragraph,
    Heading,
    Anchor,
    Image,
    Input,
    TextArea,
    Select,
    Option,
    OptGroup,
    Button,
    Form,
    Label,
    FieldSet,
    Legend,
    UList,
    OList,
    Li,
    Table,
    TableSection,
    TableRow,
    TableCell,
    TableCaption,
    TableCol,
    IFrame,
    FencedFrame,
    PersistentWidget,
    Template,
    Slot,
    SelectedContent,
    Canvas,
    Video,
    Audio,
    Br,
    Hr,
    Pre,
    Quote,
    DList,
    Dialog,
    Details,
    Progress,
    Meter,
    Output,
    DataList,
    Picture,
    Source,
    Time,
    Data,
    Base,
    Object,
    Embed,
    Area,
    Map,
    Mod,
    Menu,
    MenuBar,
    MenuList,
    SubMenu,
    MenuItem,
    MenuItemCheckbox,
    MenuItemRadio,
    Marquee,
    FrameSet,
    Frame,
    Font,
    Directory,
    Param,
    Track,
    Geolocation,
    Install,
    UserMedia,
    Camera,
    Microphone,
    Unknown,
    Generic,
    Svg,
    SvgG,
    SvgDefs,
    SvgSwitch,
    SvgDesc,
    SvgMetadata,
    SvgTitle,
    SvgMPath,
    SvgImage,
    SvgForeignObject,
    SvgUse,
    SvgText,
    SvgTSpan,
    SvgTextPath,
    SvgA,
    SvgRoot,
    SvgSymbol,
    SvgView,
    SvgClipPath,
    SvgMask,
    SvgPattern,
    SvgLinearGradient,
    SvgRadialGradient,
    SvgFilter,
    SvgMarker,
    SvgStop,
    SvgScript,
    SvgStyle,
    SvgPath,
    SvgPolyline,
    SvgPolygon,
    SvgRect,
    SvgCircle,
    SvgEllipse,
    SvgLine,
    SvgFeBlend,
    SvgFeColorMatrix,
    SvgFeComponentTransfer,
    SvgFeFuncR,
    SvgFeFuncG,
    SvgFeFuncB,
    SvgFeFuncA,
    SvgFeComposite,
    SvgFeConvolveMatrix,
    SvgFeDiffuseLighting,
    SvgFeDistantLight,
    SvgFePointLight,
    SvgFeSpotLight,
    SvgFeDisplacementMap,
    SvgFeDropShadow,
    SvgFeFlood,
    SvgFeGaussianBlur,
    SvgFeImage,
    SvgFeMerge,
    SvgFeMergeNode,
    SvgFeMorphology,
    SvgFeOffset,
    SvgFeSpecularLighting,
    SvgFeTile,
    SvgFeTurbulence,
    SvgAnimate,
    SvgSet,
    SvgAnimateMotion,
    SvgAnimateTransform,
    MathMl,
    MathMlA,
    Other,
}

pub fn class_for(dom: &Dom, id: NodeId) -> ElClass {
    let Ok(e) = dom.element(id) else { return ElClass::Other };
    if e.namespace() == &markup5ever::ns!(svg) {
        return match &*e.name.local {
            "svg" => ElClass::SvgRoot,
            "symbol" => ElClass::SvgSymbol,
            "view" => ElClass::SvgView,
            "a" => ElClass::SvgA,
            // SVGGraphicsElement interfaces (SVG 2).
            "stop" => ElClass::SvgStop,
            "script" => ElClass::SvgScript,
            "style" => ElClass::SvgStyle,
            "path" => ElClass::SvgPath,
            "polyline" => ElClass::SvgPolyline,
            "polygon" => ElClass::SvgPolygon,
            "rect" => ElClass::SvgRect,
            "circle" => ElClass::SvgCircle,
            "ellipse" => ElClass::SvgEllipse,
            "line" => ElClass::SvgLine,
            "g" => ElClass::SvgG,
            "defs" => ElClass::SvgDefs,
            "switch" => ElClass::SvgSwitch,
            "desc" => ElClass::SvgDesc,
            "metadata" => ElClass::SvgMetadata,
            "title" => ElClass::SvgTitle,
            "mpath" => ElClass::SvgMPath,
            "image" => ElClass::SvgImage,
            "foreignObject" => ElClass::SvgForeignObject,
            "use" => ElClass::SvgUse,
            "text" => ElClass::SvgText,
            "tspan" => ElClass::SvgTSpan,
            "textPath" => ElClass::SvgTextPath,
            "clipPath" => ElClass::SvgClipPath,
            "mask" => ElClass::SvgMask,
            "pattern" => ElClass::SvgPattern,
            "linearGradient" => ElClass::SvgLinearGradient,
            "radialGradient" => ElClass::SvgRadialGradient,
            "filter" => ElClass::SvgFilter,
            "marker" => ElClass::SvgMarker,
            "feBlend" => ElClass::SvgFeBlend,
            "feColorMatrix" => ElClass::SvgFeColorMatrix,
            "feComponentTransfer" => ElClass::SvgFeComponentTransfer,
            "feFuncR" => ElClass::SvgFeFuncR,
            "feFuncG" => ElClass::SvgFeFuncG,
            "feFuncB" => ElClass::SvgFeFuncB,
            "feFuncA" => ElClass::SvgFeFuncA,
            "feComposite" => ElClass::SvgFeComposite,
            "feConvolveMatrix" => ElClass::SvgFeConvolveMatrix,
            "feDiffuseLighting" => ElClass::SvgFeDiffuseLighting,
            "feDistantLight" => ElClass::SvgFeDistantLight,
            "fePointLight" => ElClass::SvgFePointLight,
            "feSpotLight" => ElClass::SvgFeSpotLight,
            "feDisplacementMap" => ElClass::SvgFeDisplacementMap,
            "feDropShadow" => ElClass::SvgFeDropShadow,
            "feFlood" => ElClass::SvgFeFlood,
            "feGaussianBlur" => ElClass::SvgFeGaussianBlur,
            "feImage" => ElClass::SvgFeImage,
            "feMerge" => ElClass::SvgFeMerge,
            "feMergeNode" => ElClass::SvgFeMergeNode,
            "feMorphology" => ElClass::SvgFeMorphology,
            "feOffset" => ElClass::SvgFeOffset,
            "feSpecularLighting" => ElClass::SvgFeSpecularLighting,
            "feTile" => ElClass::SvgFeTile,
            "feTurbulence" => ElClass::SvgFeTurbulence,
            "animate" => ElClass::SvgAnimate,
            "set" => ElClass::SvgSet,
            "animateMotion" => ElClass::SvgAnimateMotion,
            "animateTransform" => ElClass::SvgAnimateTransform,
            _ => ElClass::Svg,
        };
    }
    if e.namespace() == &markup5ever::ns!(mathml) {
        return if &*e.name.local == "a" { ElClass::MathMlA } else { ElClass::MathMl };
    }
    if !e.is_html() {
        return ElClass::Other;
    }
    if e.flags & pyro_dom::node::element_flags::CUSTOM_FAILED != 0
        && e.is_value.is_none() && dom.custom_definition_owner(id).is_ok_and(|owner| owner.is_none())
    {
        // The failed fallback created by synchronous autonomous construction
        // never received a definition. A failed upgrade keeps its own class.
        return ElClass::Unknown;
    }
    html_class_for_local(&e.name.local)
}

/// The interface class of an HTML element named `local` (HTML "element interface").
pub fn html_class_for_local(local: &str) -> ElClass {
    use ElClass::*;
    match local {
        "html" => Html,
        "head" => Head,
        "body" => Body,
        "title" => Title,
        "meta" => Meta,
        "link" => Link,
        "style" => Style,
        "script" => Script,
        "div" => Div,
        "span" => Span,
        "p" => Paragraph,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Heading,
        "a" => Anchor,
        "img" => Image,
        "input" => Input,
        "textarea" => TextArea,
        "select" => Select,
        "option" => Option,
        "optgroup" => OptGroup,
        "button" => Button,
        "form" => Form,
        "label" => Label,
        "fieldset" => FieldSet,
        "legend" => Legend,
        "ul" => UList,
        "ol" => OList,
        "li" => Li,
        "table" => Table,
        "thead" | "tbody" | "tfoot" => TableSection,
        "tr" => TableRow,
        "td" | "th" => TableCell,
        "caption" => TableCaption,
        "col" | "colgroup" => TableCol,
        "iframe" => IFrame,
        "fencedframe" => FencedFrame,
        "persistentwidget" => PersistentWidget,
        "template" => Template,
        "slot" => Slot,
        "selectedcontent" => SelectedContent,
        "canvas" => Canvas,
        "video" => Video,
        "audio" => Audio,
        "br" => Br,
        "hr" => Hr,
        "pre" | "listing" | "xmp" => Pre,
        "blockquote" | "q" => Quote,
        "dl" => DList,
        "dialog" => Dialog,
        "details" => Details,
        "progress" => Progress,
        "meter" => Meter,
        "output" => Output,
        "datalist" => DataList,
        "picture" => Picture,
        "source" => Source,
        "time" => Time,
        "data" => Data,
        "base" => Base,
        "object" => Object,
        "embed" => Embed,
        "area" => Area,
        "map" => Map,
        "ins" | "del" => Mod,
        "menu" => Menu,
        "menubar" => MenuBar,
        "menulist" => MenuList,
        "submenu" => SubMenu,
        "menuitem" => MenuItem,
        "menuitemcheckbox" => MenuItemCheckbox,
        "menuitemradio" => MenuItemRadio,
        "marquee" => Marquee,
        "frameset" => FrameSet,
        "frame" => Frame,
        "font" => Font,
        "dir" => Directory,
        "param" => Param,
        "track" => Track,
        // Permission elements (WICG PEPC, tentative).
        "geolocation" => Geolocation,
        "install" => Install,
        "usermedia" => UserMedia,
        "camera" => Camera,
        "microphone" => Microphone,
        "applet" | "bgsound" | "blink" | "isindex" | "keygen" | "multicol" | "nextid" | "spacer" => Unknown,
        "abbr" | "address" | "article" | "aside" | "b" | "bdi" | "bdo" | "cite" | "code" | "dd" | "dfn" | "dt"
        | "em" | "figcaption" | "figure" | "footer" | "header" | "hgroup" | "i" | "kbd" | "main" | "mark" | "nav"
        | "noscript" | "rb" | "rp" | "rt" | "rtc" | "ruby" | "s" | "samp" | "search" | "section" | "small" | "strong" | "sub"
        | "summary" | "sup" | "u" | "var" | "wbr" | "center" | "nobr" | "noembed" | "noframes" | "plaintext"
        | "big" | "strike" | "tt" | "acronym" | "basefont" => Generic,
        l if pyro_dom::dom::is_valid_custom_element_name(l) => Generic,
        _ => Unknown,
    }
}

pub fn wrap_element<'s>(s: &Scope<'s>, class: ElClass, d: NodeData, k: Option<IdentityKey>) -> JsResult<Object<'s>> {
    use ElClass::*;
    match class {
        Html => s.wrap::<HtmlHtmlElement>(d, k),
        Head => s.wrap::<HtmlHeadElement>(d, k),
        Body => s.wrap::<HtmlBodyElement>(d, k),
        Title => s.wrap::<HtmlTitleElement>(d, k),
        Meta => s.wrap::<HtmlMetaElement>(d, k),
        Link => s.wrap::<HtmlLinkElement>(d, k),
        Style => s.wrap::<HtmlStyleElement>(d, k),
        Script => s.wrap::<HtmlScriptElement>(d, k),
        Div => s.wrap::<HtmlDivElement>(d, k),
        Span => s.wrap::<HtmlSpanElement>(d, k),
        Paragraph => s.wrap::<HtmlParagraphElement>(d, k),
        Heading => s.wrap::<HtmlHeadingElement>(d, k),
        Anchor => s.wrap::<HtmlAnchorElement>(d, k),
        Image => s.wrap::<HtmlImageElement>(d, k),
        Input => s.wrap::<HtmlInputElement>(d, k),
        TextArea => s.wrap::<HtmlTextAreaElement>(d, k),
        Select => s.wrap::<HtmlSelectElement>(d, k),
        Option => s.wrap::<HtmlOptionElement>(d, k),
        OptGroup => s.wrap::<HtmlOptGroupElement>(d, k),
        Button => s.wrap::<HtmlButtonElement>(d, k),
        Form => s.wrap::<HtmlFormElement>(d, k),
        Label => s.wrap::<HtmlLabelElement>(d, k),
        FieldSet => s.wrap::<HtmlFieldSetElement>(d, k),
        Legend => s.wrap::<HtmlLegendElement>(d, k),
        UList => s.wrap::<HtmlUListElement>(d, k),
        OList => s.wrap::<HtmlOListElement>(d, k),
        Li => s.wrap::<HtmlLiElement>(d, k),
        Table => s.wrap::<HtmlTableElement>(d, k),
        TableSection => s.wrap::<HtmlTableSectionElement>(d, k),
        TableRow => s.wrap::<HtmlTableRowElement>(d, k),
        TableCell => s.wrap::<HtmlTableCellElement>(d, k),
        TableCaption => s.wrap::<HtmlTableCaptionElement>(d, k),
        TableCol => s.wrap::<HtmlTableColElement>(d, k),
        IFrame => s.wrap::<HtmlIFrameElement>(d, k),
        FencedFrame => s.wrap::<HtmlFencedFrameElement>(d, k),
        PersistentWidget => s.wrap::<HtmlPersistentWidgetElement>(d, k),
        Template => s.wrap::<HtmlTemplateElement>(d, k),
        Slot => s.wrap::<HtmlSlotElement>(d, k),
        SelectedContent => s.wrap::<HtmlSelectedContentElement>(d, k),
        Canvas => s.wrap::<HtmlCanvasElement>(d, k),
        Video => s.wrap::<HtmlVideoElement>(d, k),
        Audio => s.wrap::<HtmlAudioElement>(d, k),
        Br => s.wrap::<HtmlBrElement>(d, k),
        Hr => s.wrap::<HtmlHrElement>(d, k),
        Pre => s.wrap::<HtmlPreElement>(d, k),
        Quote => s.wrap::<HtmlQuoteElement>(d, k),
        DList => s.wrap::<HtmlDListElement>(d, k),
        Dialog => s.wrap::<HtmlDialogElement>(d, k),
        Details => s.wrap::<HtmlDetailsElement>(d, k),
        Progress => s.wrap::<HtmlProgressElement>(d, k),
        Meter => s.wrap::<HtmlMeterElement>(d, k),
        Output => s.wrap::<HtmlOutputElement>(d, k),
        DataList => s.wrap::<HtmlDataListElement>(d, k),
        Picture => s.wrap::<HtmlPictureElement>(d, k),
        Source => s.wrap::<HtmlSourceElement>(d, k),
        Time => s.wrap::<HtmlTimeElement>(d, k),
        Data => s.wrap::<HtmlDataElement>(d, k),
        Base => s.wrap::<HtmlBaseElement>(d, k),
        Object => s.wrap::<HtmlObjectElement>(d, k),
        Embed => s.wrap::<HtmlEmbedElement>(d, k),
        Area => s.wrap::<HtmlAreaElement>(d, k),
        Map => s.wrap::<HtmlMapElement>(d, k),
        Mod => s.wrap::<HtmlModElement>(d, k),
        Menu => s.wrap::<HtmlMenuElement>(d, k),
        MenuBar => s.wrap::<HtmlMenuBarElement>(d, k),
        MenuList => s.wrap::<HtmlMenuListElement>(d, k),
        SubMenu => s.wrap::<HtmlSubMenuElement>(d, k),
        MenuItem => s.wrap::<HtmlMenuItemElement>(d, k),
        MenuItemCheckbox => s.wrap::<HtmlMenuItemCheckboxElement>(d, k),
        MenuItemRadio => s.wrap::<HtmlMenuItemRadioElement>(d, k),
        Marquee => s.wrap::<HtmlMarqueeElement>(d, k),
        FrameSet => s.wrap::<HtmlFrameSetElement>(d, k),
        Frame => s.wrap::<HtmlFrameElement>(d, k),
        Font => s.wrap::<HtmlFontElement>(d, k),
        Directory => s.wrap::<HtmlDirectoryElement>(d, k),
        Param => s.wrap::<HtmlParamElement>(d, k),
        Track => s.wrap::<HtmlTrackElement>(d, k),
        Geolocation => s.wrap::<HtmlGeolocationElement>(d, k),
        Install => s.wrap::<HtmlInstallElement>(d, k),
        UserMedia => s.wrap::<HtmlUserMediaElement>(d, k),
        Camera => s.wrap::<HtmlCameraElement>(d, k),
        Microphone => s.wrap::<HtmlMicrophoneElement>(d, k),
        Unknown => s.wrap::<HtmlUnknownElement>(d, k),
        Generic => s.wrap::<HtmlElement>(d, k),
        Svg => s.wrap::<SvgElement>(d, k),
        SvgG => s.wrap::<SvgGElement>(d, k),
        SvgDefs => s.wrap::<SvgDefsElement>(d, k),
        SvgSwitch => s.wrap::<SvgSwitchElement>(d, k),
        SvgDesc => s.wrap::<SvgDescElement>(d, k),
        SvgMetadata => s.wrap::<SvgMetadataElement>(d, k),
        SvgTitle => s.wrap::<SvgTitleElement>(d, k),
        SvgMPath => s.wrap::<SvgMPathElement>(d, k),
        SvgImage => s.wrap::<SvgImageElement>(d, k),
        SvgForeignObject => s.wrap::<SvgForeignObjectElement>(d, k),
        SvgUse => s.wrap::<SvgUseElement>(d, k),
        SvgText => s.wrap::<SvgTextElement>(d, k),
        SvgTSpan => s.wrap::<SvgTSpanElement>(d, k),
        SvgTextPath => s.wrap::<SvgTextPathElement>(d, k),
        SvgA => s.wrap::<SvgAElement>(d, k),
        SvgRoot => s.wrap::<SvgSvgElement>(d, k),
        SvgSymbol => s.wrap::<SvgSymbolElement>(d, k),
        SvgView => s.wrap::<SvgViewElement>(d, k),
        SvgClipPath => s.wrap::<SvgClipPathElement>(d, k),
        SvgMask => s.wrap::<SvgMaskElement>(d, k),
        SvgPattern => s.wrap::<SvgPatternElement>(d, k),
        SvgLinearGradient => s.wrap::<SvgLinearGradientElement>(d, k),
        SvgRadialGradient => s.wrap::<SvgRadialGradientElement>(d, k),
        SvgFilter => s.wrap::<SvgFilterElement>(d, k),
        SvgMarker => s.wrap::<SvgMarkerElement>(d, k),
        SvgStop => s.wrap::<SvgStopElement>(d, k),
        SvgScript => s.wrap::<SvgScriptElement>(d, k),
        SvgStyle => s.wrap::<SvgStyleElement>(d, k),
        SvgPath => s.wrap::<SvgPathElement>(d, k),
        SvgPolyline => s.wrap::<SvgPolylineElement>(d, k),
        SvgPolygon => s.wrap::<SvgPolygonElement>(d, k),
        SvgRect => s.wrap::<SvgRectElement>(d, k),
        SvgCircle => s.wrap::<SvgCircleElement>(d, k),
        SvgEllipse => s.wrap::<SvgEllipseElement>(d, k),
        SvgLine => s.wrap::<SvgLineElement>(d, k),
        SvgFeBlend => s.wrap::<SvgFeBlendElement>(d, k),
        SvgFeColorMatrix => s.wrap::<SvgFeColorMatrixElement>(d, k),
        SvgFeComponentTransfer => s.wrap::<SvgFeComponentTransferElement>(d, k),
        SvgFeFuncR => s.wrap::<SvgFeFuncRElement>(d, k),
        SvgFeFuncG => s.wrap::<SvgFeFuncGElement>(d, k),
        SvgFeFuncB => s.wrap::<SvgFeFuncBElement>(d, k),
        SvgFeFuncA => s.wrap::<SvgFeFuncAElement>(d, k),
        SvgFeComposite => s.wrap::<SvgFeCompositeElement>(d, k),
        SvgFeConvolveMatrix => s.wrap::<SvgFeConvolveMatrixElement>(d, k),
        SvgFeDiffuseLighting => s.wrap::<SvgFeDiffuseLightingElement>(d, k),
        SvgFeDistantLight => s.wrap::<SvgFeDistantLightElement>(d, k),
        SvgFePointLight => s.wrap::<SvgFePointLightElement>(d, k),
        SvgFeSpotLight => s.wrap::<SvgFeSpotLightElement>(d, k),
        SvgFeDisplacementMap => s.wrap::<SvgFeDisplacementMapElement>(d, k),
        SvgFeDropShadow => s.wrap::<SvgFeDropShadowElement>(d, k),
        SvgFeFlood => s.wrap::<SvgFeFloodElement>(d, k),
        SvgFeGaussianBlur => s.wrap::<SvgFeGaussianBlurElement>(d, k),
        SvgFeImage => s.wrap::<SvgFeImageElement>(d, k),
        SvgFeMerge => s.wrap::<SvgFeMergeElement>(d, k),
        SvgFeMergeNode => s.wrap::<SvgFeMergeNodeElement>(d, k),
        SvgFeMorphology => s.wrap::<SvgFeMorphologyElement>(d, k),
        SvgFeOffset => s.wrap::<SvgFeOffsetElement>(d, k),
        SvgFeSpecularLighting => s.wrap::<SvgFeSpecularLightingElement>(d, k),
        SvgFeTile => s.wrap::<SvgFeTileElement>(d, k),
        SvgFeTurbulence => s.wrap::<SvgFeTurbulenceElement>(d, k),
        SvgAnimate => s.wrap::<crate::svg_animation_element::SvgAnimateElement>(d, k),
        SvgSet => s.wrap::<crate::svg_animation_element::SvgSetElement>(d, k),
        SvgAnimateMotion => s.wrap::<crate::svg_animation_element::SvgAnimateMotionElement>(d, k),
        SvgAnimateTransform => s.wrap::<crate::svg_animation_element::SvgAnimateTransformElement>(d, k),
        MathMl => s.wrap::<MathMlElement>(d, k),
        MathMlA => s.wrap::<MathMlAnchorElement>(d, k),
        Other => s.wrap::<Element>(d, k),
    }
}

/// Fast path of [`wrap_element`] for owned tracked wrappers of common HTML
/// elements: uses [`Scope::wrap_tracked_with`] to pass the new [`WrapperRef`]
/// directly to `on_ref` without `JSObjectGetPrivate` or brand checks.
/// Returns `Ok(Ok(obj))` on the fast path, or `Ok(Err(d))` if `class` should
/// fall back to [`wrap_element`].
pub fn try_wrap_element_tracked<'s>(
    s: &Scope<'s>,
    class: ElClass,
    d: NodeData,
    kept: bool,
    on_ref: impl FnOnce(&NodeData, pyro_js::WrapperRef),
) -> JsResult<Result<Object<'s>, NodeData>> {
    use ElClass::*;
    let obj = match class {
        Div => s.wrap_tracked_with::<HtmlDivElement>(d, kept, on_ref)?,
        Span => s.wrap_tracked_with::<HtmlSpanElement>(d, kept, on_ref)?,
        Paragraph => s.wrap_tracked_with::<HtmlParagraphElement>(d, kept, on_ref)?,
        Generic => s.wrap_tracked_with::<HtmlElement>(d, kept, on_ref)?,
        Li => s.wrap_tracked_with::<HtmlLiElement>(d, kept, on_ref)?,
        Anchor => s.wrap_tracked_with::<HtmlAnchorElement>(d, kept, on_ref)?,
        Button => s.wrap_tracked_with::<HtmlButtonElement>(d, kept, on_ref)?,
        Input => s.wrap_tracked_with::<HtmlInputElement>(d, kept, on_ref)?,
        Label => s.wrap_tracked_with::<HtmlLabelElement>(d, kept, on_ref)?,
        Heading => s.wrap_tracked_with::<HtmlHeadingElement>(d, kept, on_ref)?,
        UList => s.wrap_tracked_with::<HtmlUListElement>(d, kept, on_ref)?,
        OList => s.wrap_tracked_with::<HtmlOListElement>(d, kept, on_ref)?,
        TableRow => s.wrap_tracked_with::<HtmlTableRowElement>(d, kept, on_ref)?,
        TableCell => s.wrap_tracked_with::<HtmlTableCellElement>(d, kept, on_ref)?,
        Image => s.wrap_tracked_with::<HtmlImageElement>(d, kept, on_ref)?,
        Form => s.wrap_tracked_with::<HtmlFormElement>(d, kept, on_ref)?,
        Option => s.wrap_tracked_with::<HtmlOptionElement>(d, kept, on_ref)?,
        Select => s.wrap_tracked_with::<HtmlSelectElement>(d, kept, on_ref)?,
        TextArea => s.wrap_tracked_with::<HtmlTextAreaElement>(d, kept, on_ref)?,
        Table => s.wrap_tracked_with::<HtmlTableElement>(d, kept, on_ref)?,
        TableSection => s.wrap_tracked_with::<HtmlTableSectionElement>(d, kept, on_ref)?,
        Br => s.wrap_tracked_with::<HtmlBrElement>(d, kept, on_ref)?,
        Pre => s.wrap_tracked_with::<HtmlPreElement>(d, kept, on_ref)?,
        Unknown => s.wrap_tracked_with::<HtmlUnknownElement>(d, kept, on_ref)?,
        _ => return Ok(Err(d)),
    };
    Ok(Ok(obj))
}

/// Fast path of [`wrap_element`] for newly created common HTML elements on
/// realms without owned tracked wrappers (system JSC): skips `lookup_identity`.
pub fn wrap_fresh_element<'s>(s: &Scope<'s>, class: ElClass, d: NodeData, k: Option<IdentityKey>) -> JsResult<Object<'s>> {
    use ElClass::*;
    match class {
        Div => s.wrap_fresh::<HtmlDivElement>(d, k),
        Span => s.wrap_fresh::<HtmlSpanElement>(d, k),
        Paragraph => s.wrap_fresh::<HtmlParagraphElement>(d, k),
        Generic => s.wrap_fresh::<HtmlElement>(d, k),
        Li => s.wrap_fresh::<HtmlLiElement>(d, k),
        Anchor => s.wrap_fresh::<HtmlAnchorElement>(d, k),
        Button => s.wrap_fresh::<HtmlButtonElement>(d, k),
        Input => s.wrap_fresh::<HtmlInputElement>(d, k),
        Label => s.wrap_fresh::<HtmlLabelElement>(d, k),
        Heading => s.wrap_fresh::<HtmlHeadingElement>(d, k),
        UList => s.wrap_fresh::<HtmlUListElement>(d, k),
        OList => s.wrap_fresh::<HtmlOListElement>(d, k),
        TableRow => s.wrap_fresh::<HtmlTableRowElement>(d, k),
        TableCell => s.wrap_fresh::<HtmlTableCellElement>(d, k),
        Image => s.wrap_fresh::<HtmlImageElement>(d, k),
        Form => s.wrap_fresh::<HtmlFormElement>(d, k),
        Option => s.wrap_fresh::<HtmlOptionElement>(d, k),
        Select => s.wrap_fresh::<HtmlSelectElement>(d, k),
        TextArea => s.wrap_fresh::<HtmlTextAreaElement>(d, k),
        Table => s.wrap_fresh::<HtmlTableElement>(d, k),
        TableSection => s.wrap_fresh::<HtmlTableSectionElement>(d, k),
        Br => s.wrap_fresh::<HtmlBrElement>(d, k),
        Pre => s.wrap_fresh::<HtmlPreElement>(d, k),
        Unknown => s.wrap_fresh::<HtmlUnknownElement>(d, k),
        other => wrap_element(s, other, d, k),
    }
}


/// The name of the interface of `class` (`HTMLButtonElement`, ...).
pub fn interface_name(class: ElClass) -> &'static str {
    use ElClass::*;
    match class {
        Html => HtmlHtmlElement::NAME,
        Head => HtmlHeadElement::NAME,
        Body => HtmlBodyElement::NAME,
        Title => HtmlTitleElement::NAME,
        Meta => HtmlMetaElement::NAME,
        Link => HtmlLinkElement::NAME,
        Style => HtmlStyleElement::NAME,
        Script => HtmlScriptElement::NAME,
        Div => HtmlDivElement::NAME,
        Span => HtmlSpanElement::NAME,
        Paragraph => HtmlParagraphElement::NAME,
        Heading => HtmlHeadingElement::NAME,
        Anchor => HtmlAnchorElement::NAME,
        Image => HtmlImageElement::NAME,
        Input => HtmlInputElement::NAME,
        TextArea => HtmlTextAreaElement::NAME,
        Select => HtmlSelectElement::NAME,
        Option => HtmlOptionElement::NAME,
        OptGroup => HtmlOptGroupElement::NAME,
        Button => HtmlButtonElement::NAME,
        Form => HtmlFormElement::NAME,
        Label => HtmlLabelElement::NAME,
        FieldSet => HtmlFieldSetElement::NAME,
        Legend => HtmlLegendElement::NAME,
        UList => HtmlUListElement::NAME,
        OList => HtmlOListElement::NAME,
        Li => HtmlLiElement::NAME,
        Table => HtmlTableElement::NAME,
        TableSection => HtmlTableSectionElement::NAME,
        TableRow => HtmlTableRowElement::NAME,
        TableCell => HtmlTableCellElement::NAME,
        TableCaption => HtmlTableCaptionElement::NAME,
        TableCol => HtmlTableColElement::NAME,
        IFrame => HtmlIFrameElement::NAME,
        FencedFrame => HtmlFencedFrameElement::NAME,
        PersistentWidget => HtmlPersistentWidgetElement::NAME,
        Template => HtmlTemplateElement::NAME,
        Slot => HtmlSlotElement::NAME,
        SelectedContent => HtmlSelectedContentElement::NAME,
        Canvas => HtmlCanvasElement::NAME,
        Video => HtmlVideoElement::NAME,
        Audio => HtmlAudioElement::NAME,
        Br => HtmlBrElement::NAME,
        Hr => HtmlHrElement::NAME,
        Pre => HtmlPreElement::NAME,
        Quote => HtmlQuoteElement::NAME,
        DList => HtmlDListElement::NAME,
        Dialog => HtmlDialogElement::NAME,
        Details => HtmlDetailsElement::NAME,
        Progress => HtmlProgressElement::NAME,
        Meter => HtmlMeterElement::NAME,
        Output => HtmlOutputElement::NAME,
        DataList => HtmlDataListElement::NAME,
        Picture => HtmlPictureElement::NAME,
        Source => HtmlSourceElement::NAME,
        Time => HtmlTimeElement::NAME,
        Data => HtmlDataElement::NAME,
        Base => HtmlBaseElement::NAME,
        Object => HtmlObjectElement::NAME,
        Embed => HtmlEmbedElement::NAME,
        Area => HtmlAreaElement::NAME,
        Map => HtmlMapElement::NAME,
        Mod => HtmlModElement::NAME,
        Menu => HtmlMenuElement::NAME,
        MenuBar => HtmlMenuBarElement::NAME,
        MenuList => HtmlMenuListElement::NAME,
        SubMenu => HtmlSubMenuElement::NAME,
        MenuItem => HtmlMenuItemElement::NAME,
        MenuItemCheckbox => HtmlMenuItemCheckboxElement::NAME,
        MenuItemRadio => HtmlMenuItemRadioElement::NAME,
        Marquee => HtmlMarqueeElement::NAME,
        FrameSet => HtmlFrameSetElement::NAME,
        Frame => HtmlFrameElement::NAME,
        Font => HtmlFontElement::NAME,
        Directory => HtmlDirectoryElement::NAME,
        Param => HtmlParamElement::NAME,
        Track => HtmlTrackElement::NAME,
        Geolocation => HtmlGeolocationElement::NAME,
        Install => HtmlInstallElement::NAME,
        UserMedia => HtmlUserMediaElement::NAME,
        Camera => HtmlCameraElement::NAME,
        Microphone => HtmlMicrophoneElement::NAME,
        Unknown => HtmlUnknownElement::NAME,
        Generic => HtmlElement::NAME,
        Svg => SvgElement::NAME,
        SvgG => SvgGElement::NAME,
        SvgDefs => SvgDefsElement::NAME,
        SvgSwitch => SvgSwitchElement::NAME,
        SvgDesc => SvgDescElement::NAME,
        SvgMetadata => SvgMetadataElement::NAME,
        SvgTitle => SvgTitleElement::NAME,
        SvgMPath => SvgMPathElement::NAME,
        SvgImage => SvgImageElement::NAME,
        SvgForeignObject => SvgForeignObjectElement::NAME,
        SvgUse => SvgUseElement::NAME,
        SvgText => SvgTextElement::NAME,
        SvgTSpan => SvgTSpanElement::NAME,
        SvgTextPath => SvgTextPathElement::NAME,
        SvgA => SvgAElement::NAME,
        SvgRoot => SvgSvgElement::NAME,
        SvgSymbol => SvgSymbolElement::NAME,
        SvgView => SvgViewElement::NAME,
        SvgClipPath => SvgClipPathElement::NAME,
        SvgMask => SvgMaskElement::NAME,
        SvgPattern => SvgPatternElement::NAME,
        SvgLinearGradient => SvgLinearGradientElement::NAME,
        SvgRadialGradient => SvgRadialGradientElement::NAME,
        SvgFilter => SvgFilterElement::NAME,
        SvgMarker => SvgMarkerElement::NAME,
        SvgStop => SvgStopElement::NAME,
        SvgScript => SvgScriptElement::NAME,
        SvgStyle => SvgStyleElement::NAME,
        SvgPath => SvgPathElement::NAME,
        SvgPolyline => SvgPolylineElement::NAME,
        SvgPolygon => SvgPolygonElement::NAME,
        SvgRect => SvgRectElement::NAME,
        SvgCircle => SvgCircleElement::NAME,
        SvgEllipse => SvgEllipseElement::NAME,
        SvgLine => SvgLineElement::NAME,
        SvgFeBlend => SvgFeBlendElement::NAME,
        SvgFeColorMatrix => SvgFeColorMatrixElement::NAME,
        SvgFeComponentTransfer => SvgFeComponentTransferElement::NAME,
        SvgFeFuncR => SvgFeFuncRElement::NAME,
        SvgFeFuncG => SvgFeFuncGElement::NAME,
        SvgFeFuncB => SvgFeFuncBElement::NAME,
        SvgFeFuncA => SvgFeFuncAElement::NAME,
        SvgFeComposite => SvgFeCompositeElement::NAME,
        SvgFeConvolveMatrix => SvgFeConvolveMatrixElement::NAME,
        SvgFeDiffuseLighting => SvgFeDiffuseLightingElement::NAME,
        SvgFeDistantLight => SvgFeDistantLightElement::NAME,
        SvgFePointLight => SvgFePointLightElement::NAME,
        SvgFeSpotLight => SvgFeSpotLightElement::NAME,
        SvgFeDisplacementMap => SvgFeDisplacementMapElement::NAME,
        SvgFeDropShadow => SvgFeDropShadowElement::NAME,
        SvgFeFlood => SvgFeFloodElement::NAME,
        SvgFeGaussianBlur => SvgFeGaussianBlurElement::NAME,
        SvgFeImage => SvgFeImageElement::NAME,
        SvgFeMerge => SvgFeMergeElement::NAME,
        SvgFeMergeNode => SvgFeMergeNodeElement::NAME,
        SvgFeMorphology => SvgFeMorphologyElement::NAME,
        SvgFeOffset => SvgFeOffsetElement::NAME,
        SvgFeSpecularLighting => SvgFeSpecularLightingElement::NAME,
        SvgFeTile => SvgFeTileElement::NAME,
        SvgFeTurbulence => SvgFeTurbulenceElement::NAME,
        SvgAnimate => crate::svg_animation_element::SvgAnimateElement::NAME,
        SvgSet => crate::svg_animation_element::SvgSetElement::NAME,
        SvgAnimateMotion => crate::svg_animation_element::SvgAnimateMotionElement::NAME,
        SvgAnimateTransform => crate::svg_animation_element::SvgAnimateTransformElement::NAME,
        MathMl => MathMlElement::NAME,
        MathMlA => MathMlAnchorElement::NAME,
        Other => Element::NAME,
    }
}

/// The interface name of an HTML element named `local`.
pub fn interface_name_for_html(local: &str) -> &'static str {
    interface_name(html_class_for_local(local))
}

/// Whether `local` names an HTML element whose interface is not `HTMLUnknownElement` (what
/// `customElements.define`'s `extends` may name).
pub fn is_known_html_element(local: &str) -> bool {
    !matches!(html_class_for_local(local), ElClass::Unknown)
}

/// The wrapper of `el`, made by `new C()` of a customized built-in element: its element
/// interface with `new_target`'s prototype.
pub(crate) fn wrap_new_html_element<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: NodeId,
    new_target: Object<'s>,
) -> JsResult<Object<'s>> {
    let class = class_for(&page.dom.borrow(), el);
    use ElClass::*;
    match class {
        Html => crate::node::wrap_new_node::<HtmlHtmlElement>(s, page, el, new_target),
        Head => crate::node::wrap_new_node::<HtmlHeadElement>(s, page, el, new_target),
        Body => crate::node::wrap_new_node::<HtmlBodyElement>(s, page, el, new_target),
        Title => crate::node::wrap_new_node::<HtmlTitleElement>(s, page, el, new_target),
        Meta => crate::node::wrap_new_node::<HtmlMetaElement>(s, page, el, new_target),
        Link => crate::node::wrap_new_node::<HtmlLinkElement>(s, page, el, new_target),
        Style => crate::node::wrap_new_node::<HtmlStyleElement>(s, page, el, new_target),
        Script => crate::node::wrap_new_node::<HtmlScriptElement>(s, page, el, new_target),
        Div => crate::node::wrap_new_node::<HtmlDivElement>(s, page, el, new_target),
        Span => crate::node::wrap_new_node::<HtmlSpanElement>(s, page, el, new_target),
        Paragraph => crate::node::wrap_new_node::<HtmlParagraphElement>(s, page, el, new_target),
        Heading => crate::node::wrap_new_node::<HtmlHeadingElement>(s, page, el, new_target),
        Anchor => crate::node::wrap_new_node::<HtmlAnchorElement>(s, page, el, new_target),
        Image => crate::node::wrap_new_node::<HtmlImageElement>(s, page, el, new_target),
        Input => crate::node::wrap_new_node::<HtmlInputElement>(s, page, el, new_target),
        TextArea => crate::node::wrap_new_node::<HtmlTextAreaElement>(s, page, el, new_target),
        Select => crate::node::wrap_new_node::<HtmlSelectElement>(s, page, el, new_target),
        Option => crate::node::wrap_new_node::<HtmlOptionElement>(s, page, el, new_target),
        OptGroup => crate::node::wrap_new_node::<HtmlOptGroupElement>(s, page, el, new_target),
        Button => crate::node::wrap_new_node::<HtmlButtonElement>(s, page, el, new_target),
        Form => crate::node::wrap_new_node::<HtmlFormElement>(s, page, el, new_target),
        Label => crate::node::wrap_new_node::<HtmlLabelElement>(s, page, el, new_target),
        FieldSet => crate::node::wrap_new_node::<HtmlFieldSetElement>(s, page, el, new_target),
        Legend => crate::node::wrap_new_node::<HtmlLegendElement>(s, page, el, new_target),
        UList => crate::node::wrap_new_node::<HtmlUListElement>(s, page, el, new_target),
        OList => crate::node::wrap_new_node::<HtmlOListElement>(s, page, el, new_target),
        Li => crate::node::wrap_new_node::<HtmlLiElement>(s, page, el, new_target),
        Table => crate::node::wrap_new_node::<HtmlTableElement>(s, page, el, new_target),
        TableSection => crate::node::wrap_new_node::<HtmlTableSectionElement>(s, page, el, new_target),
        TableRow => crate::node::wrap_new_node::<HtmlTableRowElement>(s, page, el, new_target),
        TableCell => crate::node::wrap_new_node::<HtmlTableCellElement>(s, page, el, new_target),
        TableCaption => crate::node::wrap_new_node::<HtmlTableCaptionElement>(s, page, el, new_target),
        TableCol => crate::node::wrap_new_node::<HtmlTableColElement>(s, page, el, new_target),
        IFrame => crate::node::wrap_new_node::<HtmlIFrameElement>(s, page, el, new_target),
        FencedFrame => crate::node::wrap_new_node::<HtmlFencedFrameElement>(s, page, el, new_target),
        PersistentWidget => crate::node::wrap_new_node::<HtmlPersistentWidgetElement>(s, page, el, new_target),
        Template => crate::node::wrap_new_node::<HtmlTemplateElement>(s, page, el, new_target),
        Slot => crate::node::wrap_new_node::<HtmlSlotElement>(s, page, el, new_target),
        SelectedContent => crate::node::wrap_new_node::<HtmlSelectedContentElement>(s, page, el, new_target),
        Canvas => crate::node::wrap_new_node::<HtmlCanvasElement>(s, page, el, new_target),
        Video => crate::node::wrap_new_node::<HtmlVideoElement>(s, page, el, new_target),
        Audio => crate::node::wrap_new_node::<HtmlAudioElement>(s, page, el, new_target),
        Br => crate::node::wrap_new_node::<HtmlBrElement>(s, page, el, new_target),
        Hr => crate::node::wrap_new_node::<HtmlHrElement>(s, page, el, new_target),
        Pre => crate::node::wrap_new_node::<HtmlPreElement>(s, page, el, new_target),
        Quote => crate::node::wrap_new_node::<HtmlQuoteElement>(s, page, el, new_target),
        DList => crate::node::wrap_new_node::<HtmlDListElement>(s, page, el, new_target),
        Dialog => crate::node::wrap_new_node::<HtmlDialogElement>(s, page, el, new_target),
        Details => crate::node::wrap_new_node::<HtmlDetailsElement>(s, page, el, new_target),
        Progress => crate::node::wrap_new_node::<HtmlProgressElement>(s, page, el, new_target),
        Meter => crate::node::wrap_new_node::<HtmlMeterElement>(s, page, el, new_target),
        Output => crate::node::wrap_new_node::<HtmlOutputElement>(s, page, el, new_target),
        DataList => crate::node::wrap_new_node::<HtmlDataListElement>(s, page, el, new_target),
        Picture => crate::node::wrap_new_node::<HtmlPictureElement>(s, page, el, new_target),
        Source => crate::node::wrap_new_node::<HtmlSourceElement>(s, page, el, new_target),
        Time => crate::node::wrap_new_node::<HtmlTimeElement>(s, page, el, new_target),
        Data => crate::node::wrap_new_node::<HtmlDataElement>(s, page, el, new_target),
        Base => crate::node::wrap_new_node::<HtmlBaseElement>(s, page, el, new_target),
        Object => crate::node::wrap_new_node::<HtmlObjectElement>(s, page, el, new_target),
        Embed => crate::node::wrap_new_node::<HtmlEmbedElement>(s, page, el, new_target),
        Area => crate::node::wrap_new_node::<HtmlAreaElement>(s, page, el, new_target),
        Map => crate::node::wrap_new_node::<HtmlMapElement>(s, page, el, new_target),
        Mod => crate::node::wrap_new_node::<HtmlModElement>(s, page, el, new_target),
        Menu => crate::node::wrap_new_node::<HtmlMenuElement>(s, page, el, new_target),
        MenuBar => crate::node::wrap_new_node::<HtmlMenuBarElement>(s, page, el, new_target),
        MenuList => crate::node::wrap_new_node::<HtmlMenuListElement>(s, page, el, new_target),
        SubMenu => crate::node::wrap_new_node::<HtmlSubMenuElement>(s, page, el, new_target),
        MenuItem => crate::node::wrap_new_node::<HtmlMenuItemElement>(s, page, el, new_target),
        MenuItemCheckbox => crate::node::wrap_new_node::<HtmlMenuItemCheckboxElement>(s, page, el, new_target),
        MenuItemRadio => crate::node::wrap_new_node::<HtmlMenuItemRadioElement>(s, page, el, new_target),
        Marquee => crate::node::wrap_new_node::<HtmlMarqueeElement>(s, page, el, new_target),
        FrameSet => crate::node::wrap_new_node::<HtmlFrameSetElement>(s, page, el, new_target),
        Frame => crate::node::wrap_new_node::<HtmlFrameElement>(s, page, el, new_target),
        Font => crate::node::wrap_new_node::<HtmlFontElement>(s, page, el, new_target),
        Directory => crate::node::wrap_new_node::<HtmlDirectoryElement>(s, page, el, new_target),
        Param => crate::node::wrap_new_node::<HtmlParamElement>(s, page, el, new_target),
        Track => crate::node::wrap_new_node::<HtmlTrackElement>(s, page, el, new_target),
        Geolocation => crate::node::wrap_new_node::<HtmlGeolocationElement>(s, page, el, new_target),
        Install => crate::node::wrap_new_node::<HtmlInstallElement>(s, page, el, new_target),
        UserMedia => crate::node::wrap_new_node::<HtmlUserMediaElement>(s, page, el, new_target),
        Camera => crate::node::wrap_new_node::<HtmlCameraElement>(s, page, el, new_target),
        Microphone => crate::node::wrap_new_node::<HtmlMicrophoneElement>(s, page, el, new_target),
        Unknown => crate::node::wrap_new_node::<HtmlUnknownElement>(s, page, el, new_target),
        Generic => crate::node::wrap_new_node::<HtmlElement>(s, page, el, new_target),
        Svg => crate::node::wrap_new_node::<SvgElement>(s, page, el, new_target),
        SvgG => crate::node::wrap_new_node::<SvgGElement>(s, page, el, new_target),
        SvgDefs => crate::node::wrap_new_node::<SvgDefsElement>(s, page, el, new_target),
        SvgSwitch => crate::node::wrap_new_node::<SvgSwitchElement>(s, page, el, new_target),
        SvgDesc => crate::node::wrap_new_node::<SvgDescElement>(s, page, el, new_target),
        SvgMetadata => crate::node::wrap_new_node::<SvgMetadataElement>(s, page, el, new_target),
        SvgTitle => crate::node::wrap_new_node::<SvgTitleElement>(s, page, el, new_target),
        SvgMPath => crate::node::wrap_new_node::<SvgMPathElement>(s, page, el, new_target),
        SvgImage => crate::node::wrap_new_node::<SvgImageElement>(s, page, el, new_target),
        SvgForeignObject => crate::node::wrap_new_node::<SvgForeignObjectElement>(s, page, el, new_target),
        SvgUse => crate::node::wrap_new_node::<SvgUseElement>(s, page, el, new_target),
        SvgText => crate::node::wrap_new_node::<SvgTextElement>(s, page, el, new_target),
        SvgTSpan => crate::node::wrap_new_node::<SvgTSpanElement>(s, page, el, new_target),
        SvgTextPath => crate::node::wrap_new_node::<SvgTextPathElement>(s, page, el, new_target),
        SvgA => crate::node::wrap_new_node::<SvgAElement>(s, page, el, new_target),
        SvgRoot => crate::node::wrap_new_node::<SvgSvgElement>(s, page, el, new_target),
        SvgSymbol => crate::node::wrap_new_node::<SvgSymbolElement>(s, page, el, new_target),
        SvgView => crate::node::wrap_new_node::<SvgViewElement>(s, page, el, new_target),
        SvgClipPath => crate::node::wrap_new_node::<SvgClipPathElement>(s, page, el, new_target),
        SvgMask => crate::node::wrap_new_node::<SvgMaskElement>(s, page, el, new_target),
        SvgPattern => crate::node::wrap_new_node::<SvgPatternElement>(s, page, el, new_target),
        SvgLinearGradient => crate::node::wrap_new_node::<SvgLinearGradientElement>(s, page, el, new_target),
        SvgRadialGradient => crate::node::wrap_new_node::<SvgRadialGradientElement>(s, page, el, new_target),
        SvgFilter => crate::node::wrap_new_node::<SvgFilterElement>(s, page, el, new_target),
        SvgMarker => crate::node::wrap_new_node::<SvgMarkerElement>(s, page, el, new_target),
        SvgStop => crate::node::wrap_new_node::<SvgStopElement>(s, page, el, new_target),
        SvgScript => crate::node::wrap_new_node::<SvgScriptElement>(s, page, el, new_target),
        SvgStyle => crate::node::wrap_new_node::<SvgStyleElement>(s, page, el, new_target),
        SvgPath => crate::node::wrap_new_node::<SvgPathElement>(s, page, el, new_target),
        SvgPolyline => crate::node::wrap_new_node::<SvgPolylineElement>(s, page, el, new_target),
        SvgPolygon => crate::node::wrap_new_node::<SvgPolygonElement>(s, page, el, new_target),
        SvgRect => crate::node::wrap_new_node::<SvgRectElement>(s, page, el, new_target),
        SvgCircle => crate::node::wrap_new_node::<SvgCircleElement>(s, page, el, new_target),
        SvgEllipse => crate::node::wrap_new_node::<SvgEllipseElement>(s, page, el, new_target),
        SvgLine => crate::node::wrap_new_node::<SvgLineElement>(s, page, el, new_target),
        SvgFeBlend => crate::node::wrap_new_node::<SvgFeBlendElement>(s, page, el, new_target),
        SvgFeColorMatrix => crate::node::wrap_new_node::<SvgFeColorMatrixElement>(s, page, el, new_target),
        SvgFeComponentTransfer => crate::node::wrap_new_node::<SvgFeComponentTransferElement>(s, page, el, new_target),
        SvgFeFuncR => crate::node::wrap_new_node::<SvgFeFuncRElement>(s, page, el, new_target),
        SvgFeFuncG => crate::node::wrap_new_node::<SvgFeFuncGElement>(s, page, el, new_target),
        SvgFeFuncB => crate::node::wrap_new_node::<SvgFeFuncBElement>(s, page, el, new_target),
        SvgFeFuncA => crate::node::wrap_new_node::<SvgFeFuncAElement>(s, page, el, new_target),
        SvgFeComposite => crate::node::wrap_new_node::<SvgFeCompositeElement>(s, page, el, new_target),
        SvgFeConvolveMatrix => crate::node::wrap_new_node::<SvgFeConvolveMatrixElement>(s, page, el, new_target),
        SvgFeDiffuseLighting => crate::node::wrap_new_node::<SvgFeDiffuseLightingElement>(s, page, el, new_target),
        SvgFeDistantLight => crate::node::wrap_new_node::<SvgFeDistantLightElement>(s, page, el, new_target),
        SvgFePointLight => crate::node::wrap_new_node::<SvgFePointLightElement>(s, page, el, new_target),
        SvgFeSpotLight => crate::node::wrap_new_node::<SvgFeSpotLightElement>(s, page, el, new_target),
        SvgFeDisplacementMap => crate::node::wrap_new_node::<SvgFeDisplacementMapElement>(s, page, el, new_target),
        SvgFeDropShadow => crate::node::wrap_new_node::<SvgFeDropShadowElement>(s, page, el, new_target),
        SvgFeFlood => crate::node::wrap_new_node::<SvgFeFloodElement>(s, page, el, new_target),
        SvgFeGaussianBlur => crate::node::wrap_new_node::<SvgFeGaussianBlurElement>(s, page, el, new_target),
        SvgFeImage => crate::node::wrap_new_node::<SvgFeImageElement>(s, page, el, new_target),
        SvgFeMerge => crate::node::wrap_new_node::<SvgFeMergeElement>(s, page, el, new_target),
        SvgFeMergeNode => crate::node::wrap_new_node::<SvgFeMergeNodeElement>(s, page, el, new_target),
        SvgFeMorphology => crate::node::wrap_new_node::<SvgFeMorphologyElement>(s, page, el, new_target),
        SvgFeOffset => crate::node::wrap_new_node::<SvgFeOffsetElement>(s, page, el, new_target),
        SvgFeSpecularLighting => crate::node::wrap_new_node::<SvgFeSpecularLightingElement>(s, page, el, new_target),
        SvgFeTile => crate::node::wrap_new_node::<SvgFeTileElement>(s, page, el, new_target),
        SvgFeTurbulence => crate::node::wrap_new_node::<SvgFeTurbulenceElement>(s, page, el, new_target),
        SvgAnimate => crate::node::wrap_new_node::<crate::svg_animation_element::SvgAnimateElement>(s, page, el, new_target),
        SvgSet => crate::node::wrap_new_node::<crate::svg_animation_element::SvgSetElement>(s, page, el, new_target),
        SvgAnimateMotion => crate::node::wrap_new_node::<crate::svg_animation_element::SvgAnimateMotionElement>(s, page, el, new_target),
        SvgAnimateTransform => crate::node::wrap_new_node::<crate::svg_animation_element::SvgAnimateTransformElement>(s, page, el, new_target),
        MathMl => crate::node::wrap_new_node::<MathMlElement>(s, page, el, new_target),
        MathMlA => crate::node::wrap_new_node::<MathMlAnchorElement>(s, page, el, new_target),
        Other => crate::node::wrap_new_node::<Element>(s, page, el, new_target),
    }
}

// ----- Element extras (layout-dependent members) --------------------------------

pub(crate) fn define_element_extras(def: &mut ClassDef<Element>) {
    def.method("getBoundingClientRect", 0, |s, n, _a| crate::layout_api::bounding_rect(s, n));
    def.method("getClientRects", 0, |s, n, _a| crate::layout_api::client_rects(s, n));
    crate::geometry_utils::define(def);
    // The scroll methods return promises (Chrome's `Promise<ScrollResult>`): a bad argument
    // rejects.
    def.promise_method("scrollIntoView", 0, |s, n, a| crate::layout_api::scroll_into_view(s, n, a));
    def.method("scrollIntoViewIfNeeded", 0, |s, n, a| crate::layout_api::scroll_into_view_if_needed(s, n, a));
    def.method("checkVisibility", 0, |s, n, a| crate::layout_api::check_visibility(s, n, a));
    def.promise_method("scroll", 0, |s, n, a| crate::layout_api::scroll_to(s, n, a, "scroll", false));
    def.promise_method("scrollTo", 0, |s, n, a| crate::layout_api::scroll_to(s, n, a, "scrollTo", false));
    def.promise_method("scrollBy", 0, |s, n, a| crate::layout_api::scroll_to(s, n, a, "scrollBy", true));
    def.accessor(
        "scrollTop",
        |s, n| crate::layout_api::scroll_get(s, n, true),
        |s, n, v| crate::layout_api::scroll_set(s, n, v, true),
    );
    def.accessor(
        "scrollLeft",
        |s, n| crate::layout_api::scroll_get(s, n, false),
        |s, n, v| crate::layout_api::scroll_set(s, n, v, false),
    );
    def.getter("currentCSSZoom", |s, n| crate::layout_api::current_css_zoom(s, n));
    def.getter("scrollWidth", |s, n| crate::layout_api::metric(s, n, "scrollWidth"));
    def.getter("scrollHeight", |s, n| crate::layout_api::metric(s, n, "scrollHeight"));
    def.getter("clientWidth", |s, n| crate::layout_api::metric(s, n, "clientWidth"));
    def.getter("clientHeight", |s, n| crate::layout_api::metric(s, n, "clientHeight"));
    def.getter("clientTop", |s, n| {
        let page = n.page();
        Ok(s.number(page.layout().client_top(&page.dom.borrow(), n.id)))
    });
    def.getter("clientLeft", |s, n| {
        let page = n.page();
        Ok(s.number(page.layout().client_left(&page.dom.borrow(), n.id)))
    });
    def.method("setPointerCapture", 1, crate::pointer_capture::set_pointer_capture);
    def.method("releasePointerCapture", 1, crate::pointer_capture::release_pointer_capture);
    def.pure_method("hasPointerCapture", 1, crate::pointer_capture::has_pointer_capture);
    def.method("animate", 1, |s, n, a| {
        let el = crate::node::wrap_node(s, n.page(), n.id)?.value();
        crate::animations::animate(s, n.page(), el, &a)
    });
    def.method("getAnimations", 0, |s, n, a| {
        let el = crate::node::wrap_node(s, n.page(), n.id)?.value();
        crate::animations::element_animations(s, n.page(), el, &a)
    });
    def.getter("activeViewTransition", crate::view_transition::active);
    def.method("startViewTransition", 0, |s, n, a| {
        let el = crate::node::wrap_node(s, n.page(), n.id)?.value();
        let scope = crate::node::wrap_node(s, n.page(), crate::view_transition::scope_id(n))?.value();
        crate::view_transition::start(s, n.page(), scope, el, a.get(0))
    });
    // ARIA reflection (ARIAMixin) for the attributes Playwright/Testing
    // Library read through properties.
    reflect_aria(def);
    reflect_aria_elements(def);
}

/// ARIA element reflection state of one element's attribute (see `PageDom::aria_refs`).
#[derive(Default)]
pub(crate) struct AriaRefs {
    /// The elements an IDL setter set (the content attribute then reads `""`).
    explicit: Option<Vec<NodeId>>,
    /// The frozen array last returned, per realm, with the elements it holds.
    cache: Option<(pyro_js::RealmId, Vec<NodeId>, pyro_js::Persistent)>,
}

/// Whether `target` is a descendant of one of `el`'s shadow-including ancestors (HTML "reflect"
/// for element references): its tree is `el`'s, or that of a shadow host around `el`.
fn aria_reference_valid(dom: &Dom, el: NodeId, target: NodeId) -> bool {
    let (Ok(target_root), Ok(mut root)) = (dom.root_node(target, false), dom.root_node(el, false)) else {
        return false;
    };
    loop {
        if root == target_root {
            return true;
        }
        match dom.fragment_host(root) {
            Ok(Some(host)) => match dom.root_node(host, false) {
                Ok(r) => root = r,
                Err(_) => return false,
            },
            _ => return false,
        }
    }
}

/// The elements `attr` of `el` refers to: the ones set explicitly while the attribute still reads
/// `""`, else the first element of `el`'s tree with each id the attribute lists (`single`: the
/// whole value is one id).
fn aria_elements(page: &PageDom, el: NodeId, attr: &'static str, single: bool) -> Vec<NodeId> {
    let dom = page.dom.borrow();
    let Some(value) = dom.get_attribute(el, attr).ok().flatten().map(str::to_owned) else {
        return Vec::new();
    };
    if value.is_empty() {
        if let Some(explicit) = page.aria_refs.borrow().get(&(el, attr)).and_then(|r| r.explicit.clone()) {
            return explicit
                .into_iter()
                .filter(|&t| dom.element(t).is_ok() && aria_reference_valid(&dom, el, t))
                .collect();
        }
    }
    let Ok(root) = dom.root_node(el, false) else { return Vec::new() };
    let lookup = |id: &str| dom.get_element_by_id(root, id).ok().flatten();
    if single {
        lookup(&value).into_iter().collect()
    } else {
        value.split_ascii_whitespace().filter_map(lookup).collect()
    }
}

fn set_aria_explicit(page: &PageDom, el: NodeId, attr: &'static str, elements: Option<Vec<NodeId>>) -> JsResult<()> {
    let mirrored = elements.clone();
    let present = elements.is_some();
    page.aria_refs.borrow_mut().entry((el, attr)).or_default().explicit = elements;
    let mut dom = page.dom.borrow_mut();
    let res = if present {
        dom.set_attribute(el, attr, "").js()
    } else {
        dom.remove_attribute(el, attr).js().map(|_| ())
    };
    if res.is_ok() {
        dom.set_aria_explicit_refs(el, attr, mirrored);
    }
    res
}

/// An Element argument of an element-reflecting setter.
fn aria_element_arg(s: &Scope<'_>, v: Value<'_>, page: &PageDom) -> JsResult<NodeId> {
    let id = crate::node::node_arg(s, v, "set")?;
    if page.dom.borrow().element(id).is_err() {
        return Err(JsError::Type("Failed to set the property: the value is not of type 'Element'.".into()));
    }
    Ok(id)
}

fn reflect_aria_elements(def: &mut ClassDef<Element>) {
    def.accessor(
        "ariaActiveDescendantElement",
        |s, n| {
            let page = n.page();
            let found = aria_elements(page, n.id, "aria-activedescendant", true).into_iter().next();
            node_value(s, page, found)
        },
        |s, n, v| {
            let page = n.page();
            let elements = if v.is_null() || v.is_undefined() { None } else { Some(vec![aria_element_arg(s, v, page)?]) };
            set_aria_explicit(page, n.id, "aria-activedescendant", elements)
        },
    );
    macro_rules! aria_elements {
        ($prop:literal, $attr:literal) => {
            def.accessor(
                $prop,
                |s, n| aria_elements_get(s, n.page(), n.id, $attr),
                |s, n, v| aria_elements_set(s, n.page(), n.id, $attr, v),
            );
        };
    }
    aria_elements!("ariaActionsElements", "aria-actions");
    aria_elements!("ariaControlsElements", "aria-controls");
    aria_elements!("ariaDescribedByElements", "aria-describedby");
    aria_elements!("ariaDetailsElements", "aria-details");
    aria_elements!("ariaErrorMessageElements", "aria-errormessage");
    aria_elements!("ariaFlowToElements", "aria-flowto");
    aria_elements!("ariaLabelledByElements", "aria-labelledby");
    aria_elements!("ariaOwnsElements", "aria-owns");
    def.method("ariaNotify", 1, |s, _, a| aria_notify(s, a, "Element"));
}

/// Shared `ARIANotifyMixin.ariaNotify(announcement, options)` validation for `Document` and `Element`.
pub(crate) fn aria_notify<'s>(s: &Scope<'s>, a: pyro_js::Args<'s>, where_name: &str) -> JsResult<Value<'s>> {
    a.require(1, &format!("{where_name}.ariaNotify"))?;
    let _announcement = dom_string(a.get(0))?;
    if let Some(opts) = a.opt(1) {
        if !opts.is_undefined() && !opts.is_null() {
            let obj = opts.as_object().ok_or_else(|| {
                JsError::Type(
                    format!("Failed to execute 'ariaNotify' on '{where_name}': The provided value is not of type 'AriaNotificationOptions'.")
                        .into(),
                )
            })?;
            let p = obj.get_atom("priority")?;
            if !p.is_undefined() {
                let s_val = dom_string(p)?;
                if s_val != "normal" && s_val != "high" {
                    return Err(JsError::Type(
                        format!("Failed to execute 'ariaNotify' on '{where_name}': The provided value '{s_val}' is not a valid enum value of type AriaNotifyPriority.")
                            .into(),
                    ));
                }
            }
        }
    }
    Ok(s.undefined())
}

/// `FrozenArray<Element>?` getter: null without the attribute (or explicit IDL elements);
/// the same frozen array while the elements stay the same.
fn aria_elements_get<'s>(s: &Scope<'s>, page: &Rc<PageDom>, el: NodeId, attr: &'static str) -> JsResult<Value<'s>> {
    if page.dom.borrow().get_attribute(el, attr).ok().flatten().is_none() {
        if let Some(r) = page.aria_refs.borrow_mut().get_mut(&(el, attr)) {
            r.explicit = None;
        }
        return Ok(s.null());
    }
    let elements = aria_elements(page, el, attr, false);
    aria_elements_frozen(s, page, el, attr, elements)
}

fn aria_elements_frozen<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: NodeId,
    key: &'static str,
    elements: Vec<NodeId>,
) -> JsResult<Value<'s>> {
    let realm = s.realm_id();
    if let Some((r, cached, array)) = page.aria_refs.borrow().get(&(el, key)).and_then(|a| a.cache.as_ref()) {
        if *r == realm && *cached == elements {
            return Ok(array.get(s));
        }
    }
    let mut items = Vec::with_capacity(elements.len());
    for &e in &elements {
        items.push(crate::node::wrap_node(s, page, e)?.value());
    }
    let array = s.array(&items)?.value();
    let freeze = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("freeze")?;
    let array = freeze.as_object().expect("Object.freeze").call(None, &[array])?;
    page.aria_refs.borrow_mut().entry((el, key)).or_default().cache =
        Some((realm, elements, pyro_js::Persistent::new(s, array)));
    Ok(array)
}

/// `ElementInternals` element-reference reflection (`ariaActionsElements`, etc.):
/// stores explicit elements without mutating content attributes, validating against
/// `el`'s shadow-including root.
fn internals_aria_reference_valid(dom: &Dom, el: NodeId, target: NodeId) -> bool {
    matches!(
        (dom.root_node(el, true), dom.root_node(target, true)),
        (Ok(er), Ok(tr)) if er == tr
    )
}

fn internals_aria_valid_elements(page: &PageDom, el: NodeId, key: &'static str) -> Option<Vec<NodeId>> {
    let explicit = page.aria_refs.borrow().get(&(el, key)).and_then(|r| r.explicit.clone())?;
    let dom = page.dom.borrow();
    Some(
        explicit
            .into_iter()
            .filter(|&t| dom.element(t).is_ok() && internals_aria_reference_valid(&dom, el, t))
            .collect(),
    )
}

fn set_internals_aria_explicit(page: &PageDom, el: NodeId, key: &'static str, elements: Option<Vec<NodeId>>) {
    let mirrored = elements.clone();
    page.aria_refs.borrow_mut().entry((el, key)).or_default().explicit = elements;
    page.dom.borrow_mut().set_aria_explicit_refs(el, key, mirrored);
}

pub(crate) fn internals_aria_element_get<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: NodeId,
    key: &'static str,
) -> JsResult<Value<'s>> {
    let found = internals_aria_valid_elements(page, el, key).and_then(|v| v.into_iter().next());
    node_value(s, page, found)
}

pub(crate) fn internals_aria_element_set(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    el: NodeId,
    key: &'static str,
    v: Value<'_>,
) -> JsResult<()> {
    let elements = if v.is_null() || v.is_undefined() { None } else { Some(vec![aria_element_arg(s, v, page)?]) };
    set_internals_aria_explicit(page, el, key, elements);
    Ok(())
}

pub(crate) fn internals_aria_elements_get<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    el: NodeId,
    key: &'static str,
) -> JsResult<Value<'s>> {
    let Some(elements) = internals_aria_valid_elements(page, el, key) else {
        return Ok(s.null());
    };
    aria_elements_frozen(s, page, el, key, elements)
}

pub(crate) fn internals_aria_elements_set(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    el: NodeId,
    key: &'static str,
    v: Value<'_>,
) -> JsResult<()> {
    if v.is_null() || v.is_undefined() {
        set_internals_aria_explicit(page, el, key, None);
        return Ok(());
    }
    let elements = parse_aria_elements_list(s, page, v)?;
    set_internals_aria_explicit(page, el, key, Some(elements));
    Ok(())
}

fn parse_aria_elements_list(s: &Scope<'_>, page: &Rc<PageDom>, v: Value<'_>) -> JsResult<Vec<NodeId>> {
    let page = page.clone();
    s.convert_sequence(v, "Failed to set ARIA element array", move |s, item| aria_element_arg(s, item, &page))
}

fn aria_elements_set(s: &Scope<'_>, page: &Rc<PageDom>, el: NodeId, attr: &'static str, v: Value<'_>) -> JsResult<()> {
    if v.is_null() || v.is_undefined() {
        return set_aria_explicit(page, el, attr, None);
    }
    let elements = parse_aria_elements_list(s, page, v)?;
    set_aria_explicit(page, el, attr, Some(elements))
}

fn reflect_aria(def: &mut ClassDef<Element>) {
    // ARIAMixin: nullable string reflection (Chrome reflects every ARIA
    // attribute as a plain string; null or undefined removes it).
    macro_rules! aria {
        ($prop:literal, $attr:literal) => {
            def.accessor(
                $prop,
                |s, n| Ok(n.page().dom.borrow().get_attribute(n.id, $attr).js()?.map_or(s.null(), |v| s.string(v))),
                |_s, n, v| {
                    if v.is_null() || v.is_undefined() {
                        n.page().dom.borrow_mut().remove_attribute(n.id, $attr).js()?;
                        Ok(())
                    } else {
                        let value = dom_string(v)?;
                        n.page().dom.borrow_mut().set_attribute(n.id, $attr, &value).js()
                    }
                },
            );
        };
    }
    macro_rules! aria_enum {
        ($prop:literal, $attr:literal, $keywords:expr, $invalid:expr) => {
            aria_enum!($prop, $attr, $keywords, None::<&str>, $invalid);
        };
        ($prop:literal, $attr:literal, $keywords:expr, $_missing:expr, $invalid:expr) => {
            def.accessor(
                $prop,
                |s, n| {
                    let dom = n.page().dom.borrow();
                    let Some(raw) = dom.get_attribute(n.id, $attr).js()? else {
                        return Ok(s.null());
                    };
                    for &kw in $keywords {
                        if raw.eq_ignore_ascii_case(kw) {
                            return Ok(s.string(kw));
                        }
                    }
                    Ok(match $invalid {
                        Some(v) => s.string(v),
                        None => s.null(),
                    })
                },
                |_s, n, v| {
                    if v.is_null() || v.is_undefined() {
                        n.page().dom.borrow_mut().remove_attribute(n.id, $attr).js()?;
                        Ok(())
                    } else {
                        let value = dom_string(v)?;
                        n.page().dom.borrow_mut().set_attribute(n.id, $attr, &value).js()
                    }
                },
            );
        };
    }
    aria!("role", "role");
    aria_enum!("ariaAtomic", "aria-atomic", &["true", "false"], None::<&str>, Some("false"));
    aria_enum!("ariaAutoComplete", "aria-autocomplete", &["inline", "list", "both", "none"], Some("none"));
    aria!("ariaBrailleLabel", "aria-braillelabel");
    aria!("ariaBrailleRoleDescription", "aria-brailleroledescription");
    aria_enum!("ariaBusy", "aria-busy", &["true", "false"], Some("false"));
    aria_enum!("ariaChecked", "aria-checked", &["true", "false", "mixed"], None::<&str>);
    aria!("ariaColCount", "aria-colcount");
    aria!("ariaColIndex", "aria-colindex");
    aria!("ariaColIndexText", "aria-colindextext");
    aria!("ariaColSpan", "aria-colspan");
    aria_enum!(
        "ariaCurrent",
        "aria-current",
        &["page", "step", "location", "date", "time", "true", "false"],
        Some("false"),
        Some("true")
    );
    aria!("ariaDescription", "aria-description");
    aria_enum!("ariaDisabled", "aria-disabled", &["true", "false"], Some("false"));
    aria_enum!("ariaExpanded", "aria-expanded", &["true", "false"], None::<&str>);
    aria_enum!(
        "ariaHasPopup",
        "aria-haspopup",
        &["true", "false", "menu", "dialog", "listbox", "tree", "grid"],
        None::<&str>,
        Some("false")
    );
    aria_enum!("ariaHidden", "aria-hidden", &["true", "false"], Some("false"));
    aria_enum!("ariaInvalid", "aria-invalid", &["true", "false", "spelling", "grammar"], Some("false"), Some("true"));
    aria!("ariaKeyShortcuts", "aria-keyshortcuts");
    aria!("ariaLabel", "aria-label");
    aria!("ariaLevel", "aria-level");
    aria_enum!("ariaLive", "aria-live", &["polite", "assertive", "off"], Some("off"));
    aria_enum!("ariaModal", "aria-modal", &["true", "false"], Some("false"));
    aria_enum!("ariaMultiLine", "aria-multiline", &["true", "false"], Some("false"));
    aria_enum!("ariaMultiSelectable", "aria-multiselectable", &["true", "false"], Some("false"));
    aria_enum!("ariaOrientation", "aria-orientation", &["horizontal", "vertical"], None::<&str>);
    aria!("ariaPlaceholder", "aria-placeholder");
    aria!("ariaPosInSet", "aria-posinset");
    aria_enum!("ariaPressed", "aria-pressed", &["true", "false", "mixed"], None::<&str>);
    aria_enum!("ariaReadOnly", "aria-readonly", &["true", "false"], Some("false"));
    aria!("ariaRelevant", "aria-relevant");
    aria_enum!("ariaRequired", "aria-required", &["true", "false"], Some("false"));
    aria!("ariaRoleDescription", "aria-roledescription");
    aria!("ariaRowCount", "aria-rowcount");
    aria!("ariaRowIndex", "aria-rowindex");
    aria!("ariaRowIndexText", "aria-rowindextext");
    aria!("ariaRowSpan", "aria-rowspan");
    aria_enum!("ariaSelected", "aria-selected", &["true", "false"], None::<&str>);
    aria!("ariaSetSize", "aria-setsize");
    aria_enum!("ariaSort", "aria-sort", &["ascending", "descending", "other", "none"], Some("none"));
    aria!("ariaValueMax", "aria-valuemax");
    aria!("ariaValueMin", "aria-valuemin");
    aria!("ariaValueNow", "aria-valuenow");
    aria!("ariaValueText", "aria-valuetext");
}

// ----- HTMLElement ------------------------------------------------------------

pub struct HtmlElement;
impl JsClass for HtmlElement {
    const NAME: &'static str = "HTMLElement";
    type Data = NodeData;
    type Parent = Element;
    fn define(def: &mut ClassDef<Self>) {
        crate::handlers::define_global(def);
        def.constructor(0, |s, nt, _a| crate::custom::construct_html_element(s, nt, "HTMLElement"));
        reflect_str!(def, "title", "title");
        reflect_str!(def, "lang", "lang");
        reflect_enum!(def, "dir", "dir", DIR);
        reflect_str!(def, "accessKey", "accesskey");
        def.getter("accessKeyLabel", |s, n| {
            let label = n.page().dom.borrow().get_attribute(n.id, "accesskey").js()?.and_then(|raw| {
                let mut tokens = raw.split_ascii_whitespace();
                let key = tokens.next()?;
                (tokens.next().is_none() && key.chars().count() == 1).then(|| {
                    if cfg!(target_os = "macos") {
                        format!("Control+Option+{key}")
                    } else {
                        format!("Alt+{key}")
                    }
                })
            });
            Ok(s.string(label.as_deref().unwrap_or("")))
        });
        reflect_enum!(def, "inputMode", "inputmode", INPUT_MODE);
        reflect_enum!(def, "enterKeyHint", "enterkeyhint", ENTER_KEY_HINT);
        reflect_enum!(def, "virtualKeyboardPolicy", "virtualkeyboardpolicy", VIRTUAL_KEYBOARD_POLICY);
        define_nonce(def);
        // `hidden` is (boolean or unrestricted double or DOMString)?: the
        // "until-found" state reads back as that string.
        def.accessor(
            "hidden",
            |s, n| {
                let dom = n.page().dom.borrow();
                Ok(match dom.get_attribute(n.id, "hidden").js()? {
                    Some(v) if v.eq_ignore_ascii_case("until-found") => s.string("until-found"),
                    Some(_) => s.boolean(true),
                    None => s.boolean(false),
                })
            },
            |_s, n, v| {
                let until_found = v.is_string() && v.to_string()?.eq_ignore_ascii_case("until-found");
                let mut dom = n.page().dom.borrow_mut();
                if until_found {
                    dom.set_attribute(n.id, "hidden", "until-found").js()
                } else if v.is_nullish() || !v.to_bool() {
                    dom.remove_attribute(n.id, "hidden").js().map(|_| ())
                } else {
                    dom.set_attribute(n.id, "hidden", "").js()
                }
            },
        );
        // HTML "computed writing suggestions value": "false" when the
        // attribute says so, or is in its default state under an element
        // whose computed value is "false".
        def.accessor(
            "writingSuggestions",
            |s, n| {
                let dom = n.page().dom.borrow();
                let mut el = Some(n.id);
                let mut value = "true";
                while let Some(e) = el {
                    match dom.get_attribute(e, "writingsuggestions").js()? {
                        Some(v) if v.eq_ignore_ascii_case("false") => {
                            value = "false";
                            break;
                        }
                        // "true", "" and an invalid value are the true state (Chromium); only a
                        // missing attribute inherits (WPT writingsuggestions "... to an invalid value").
                        Some(_) => break,
                        None => el = dom.parent_element(e).js()?,
                    }
                }
                Ok(s.string(value))
            },
            |_s, n, v| {
                let value = v.to_string()?;
                n.page().dom.borrow_mut().set_attribute(n.id, "writingsuggestions", &value).js()
            },
        );
        reflect_bool!(def, "inert", "inert");
        reflect_clamped_ulong!(def, "headingOffset", "headingoffset", 0, 0, 8);
        reflect_bool!(def, "headingReset", "headingreset");
        def.accessor(
            "popover",
            |s, n| {
                let dom = n.page().dom.borrow();
                Ok(dom.get_attribute(n.id, "popover").js()?.map_or(s.null(), |value| {
                    s.string(pyro_dom::PopoverType::from_value(value).keyword())
                }))
            },
            |_s, n, value| {
                if value.is_nullish() {
                    n.page().dom.borrow_mut().remove_attribute(n.id, "popover").js()?;
                    return Ok(());
                }
                set_attr(n, "popover", &dom_string(value)?)
            },
        );
        define_focus_attributes(def);
        def.accessor(
            "draggable",
            // HTML: true and false are ASCII case-insensitive keywords; otherwise
            // (the auto state) img elements and a elements with an href are draggable.
            |s, n| {
                let dom = n.page().dom.borrow();
                let draggable = match dom.get_attribute(n.id, "draggable").js()? {
                    Some(v) if v.eq_ignore_ascii_case("true") => true,
                    Some(v) if v.eq_ignore_ascii_case("false") => false,
                    _ => {
                        is_html(&dom, n.id, &["img"])
                            || (is_html(&dom, n.id, &["a"]) && dom.get_attribute(n.id, "href").js()?.is_some())
                    }
                };
                Ok(s.boolean(draggable))
            },
            |_s, n, v| {
                n.page()
                    .dom
                    .borrow_mut()
                    .set_attribute(n.id, "draggable", if v.to_bool() { "true" } else { "false" })
                    .js()
            },
        );
        // HTML "autocapitalization": the own autocapitalization hint (the attribute's state,
        // else an inheriting form control's form owner's), "" for the default state.
        def.accessor(
            "autocapitalize",
            |s, n| Ok(s.string(autocapitalize_hint(&n.page().dom.borrow(), n.id))),
            |_s, n, v| set_attr(n, "autocapitalize", &dom_string(v)?),
        );
        // HTML "autocorrection": the used autocorrection state, as a boolean.
        def.accessor(
            "autocorrect",
            |s, n| Ok(s.boolean(autocorrect_on(&n.page().dom.borrow(), n.id))),
            |_s, n, v| set_attr(n, "autocorrect", if v.to_bool() { "on" } else { "off" }),
        );
        def.accessor(
            "spellcheck",
            |s, n| {
                // HTML "checking enabled": the nearest inclusive ancestor whose `spellcheck` is a
                // keyword (ASCII case-insensitive: "" or "true", "false") decides; else true.
                let dom = n.page().dom.borrow();
                let mut cur = Some(n.id);
                while let Some(c) = cur {
                    match dom.get_attribute(c, "spellcheck").ok().flatten() {
                        Some(v) if v.is_empty() || v.eq_ignore_ascii_case("true") => return Ok(s.boolean(true)),
                        Some(v) if v.eq_ignore_ascii_case("false") => return Ok(s.boolean(false)),
                        _ => cur = dom.parent_element(c).js()?,
                    }
                }
                Ok(s.boolean(true))
            },
            |_s, n, v| {
                n.page()
                    .dom
                    .borrow_mut()
                    .set_attribute(n.id, "spellcheck", if v.to_bool() { "true" } else { "false" })
                    .js()
            },
        );
        def.accessor(
            "translate",
            |s, n| Ok(s.boolean(translation_enabled(&n.page().dom.borrow(), n.id))),
            |_s, n, v| {
                n.page().dom.borrow_mut().set_attribute(n.id, "translate", if v.to_bool() { "yes" } else { "no" }).js()
            },
        );
        def.accessor(
            "contentEditable",
            |s, n| {
                let dom = n.page().dom.borrow();
                // The keywords are ASCII case-insensitive ("TRUE" is "true").
                let value = dom.get_attribute(n.id, "contenteditable").js()?.map(str::to_ascii_lowercase);
                Ok(s.string(match value.as_deref() {
                    Some("" | "true") => "true",
                    Some("false") => "false",
                    Some("plaintext-only") => "plaintext-only",
                    _ => "inherit",
                }))
            },
            |_s, n, v| {
                let v = dom_string(v)?.to_ascii_lowercase();
                let mut dom = n.page().dom.borrow_mut();
                match v.as_str() {
                    "inherit" => {
                        dom.remove_attribute(n.id, "contenteditable").js()?;
                    }
                    "true" | "false" | "plaintext-only" => dom.set_attribute(n.id, "contenteditable", &v).js()?,
                    _ => {
                        return Err(JsError::dom(
                            "SyntaxError",
                            "The value provided is not 'true', 'false', 'plaintext-only', or 'inherit'.",
                        ))
                    }
                }
                Ok(())
            },
        );
        def.getter("isContentEditable", |s, n| {
            let dom = n.page().dom.borrow();
            let mut cur = Some(n.id);
            while let Some(c) = cur {
                match dom.get_attribute(c, "contenteditable").ok().flatten().map(str::to_ascii_lowercase).as_deref() {
                    Some("" | "true" | "plaintext-only") => return Ok(s.boolean(true)),
                    Some("false") => return Ok(s.boolean(false)),
                    _ => cur = dom.parent_element(c).js()?,
                }
            }
            // `designMode` makes the body's content editable.
            Ok(s.boolean(crate::editing::in_design_mode_content(&dom, n.id)))
        });
        def.getter("dataset", |s, n| Ok(collections::dataset(s, n.page(), n.id)?.value()));
        def.accessor(
            "editContext",
            |s, n| crate::edit_context::get_element_edit_context(s, n.page(), n.id),
            |s, n, v| crate::edit_context::set_element_edit_context(s, n.page(), n.id, v),
        );
        // [PutForwards=cssText]
        def.put_forwards("style", |s, n| Ok(crate::css::inline_style(s, n.page(), n.id)?.value()), "cssText");
        // CSS Typed OM: the inline declarations as a StylePropertyMap.
        def.getter("attributeStyleMap", |s, n| {
            let el = crate::node::wrap_node(s, n.page(), n.id)?.value();
            crate::typed_om::attribute_style_map(s, n.page(), el)
        });
        def.accessor("innerText", crate::layout_api::inner_text, crate::layout_api::set_inner_text);
        def.accessor("outerText", crate::layout_api::inner_text, crate::layout_api::set_outer_text);
        def.getter("offsetParent", crate::layout_api::offset_parent);
        // CSSOM View (the WPT tests call it as a method).
        def.method("scrollParent", 0, |s, n, _a| {
            let page = n.page();
            crate::animation_events::layout_flush(page, n.id);
            let parent = {
                let layout = page.layout();
                let dom = page.dom.borrow();
                let doc = dom.node_document(n.id).js()?;
                let scrolling = if dom.document_data(doc).js()?.quirks == pyro_dom::QuirksMode::Quirks {
                    dom.body(doc).js()?
                } else {
                    dom.document_element(doc).js()?
                };
                layout.scroll_parent(&dom, n.id, scrolling)
            };
            crate::node::node_value(s, page, parent)
        });
        def.getter("offsetTop", |s, n| crate::layout_api::metric(s, n, "offsetTop"));
        def.getter("offsetLeft", |s, n| crate::layout_api::metric(s, n, "offsetLeft"));
        def.getter("offsetWidth", |s, n| crate::layout_api::metric(s, n, "offsetWidth"));
        def.getter("offsetHeight", |s, n| crate::layout_api::metric(s, n, "offsetHeight"));
        def.method("click", 0, |s, n, _a| {
            crate::input::element_click(n.page(), n.id);
            Ok(s.undefined())
        });
        def.method("focus", 0, focus_element);
        def.method("blur", 0, |s, n, _a| {
            crate::input::blur_element(n.page(), n.id);
            Ok(s.undefined())
        });
        def.method("attachInternals", 0, |s, n, a| crate::internals::attach(s, n.page(), n.id, a.get(0)));
        // The popover methods act for the document the element is in now: a popover moved into
        // another frame's document (sharing this DOM) is that page's.
        def.method("showPopover", 0, |s, n, a| {
            let source = crate::popover::source_option(s, a.get(0))?;
            crate::popover::show_popover(&popover_page(n), n.id, true, source)?;
            Ok(s.undefined())
        });
        def.method("hidePopover", 0, |s, n, _a| {
            crate::popover::hide_popover(&popover_page(n), n.id, true, true, true, None)?;
            Ok(s.undefined())
        });
        def.method("togglePopover", 0, |s, n, a| {
            // `force` is a boolean or a dictionary with `force` and `source`.
            let (force, source) = match a.get(0) {
                v if v.is_undefined() => (None, None),
                v => match v.as_object() {
                    Some(options) => (
                        Some(options.get_atom("force")?).filter(|f| !f.is_undefined()).map(|f| f.to_bool()),
                        crate::popover::source_option(s, v)?,
                    ),
                    None => (Some(v.to_bool()), None),
                },
            };
            let page = &popover_page(n);
            let showing = page.dom.borrow().is_popover_showing(n.id);
            match force {
                // Already in the wanted state: only the validity errors.
                Some(want) if want == showing => {
                    crate::popover::check_popover_validity(page, n.id, showing, true)?;
                }
                _ if showing => crate::popover::hide_popover(page, n.id, true, true, true, source)?,
                _ => crate::popover::show_popover(page, n.id, true, source)?,
            }
            let now_showing = page.dom.borrow().is_popover_showing(n.id);
            Ok(s.boolean(now_showing))
        });
    }
}

simple_class!(HtmlUnknownElement, "HTMLUnknownElement", HtmlElement);
simple_class!(HtmlHtmlElement, "HTMLHtmlElement", HtmlElement, |def| {
    reflect_str!(def, "version", "version");
});
simple_class!(HtmlHeadElement, "HTMLHeadElement", HtmlElement);
simple_class!(HtmlBodyElement, "HTMLBodyElement", HtmlElement, |def| {
    crate::handlers::define_window_reflecting(def);
    reflect_str_nn!(def, "text", "text");
    reflect_str_nn!(def, "link", "link");
    reflect_str_nn!(def, "vLink", "vlink");
    reflect_str_nn!(def, "aLink", "alink");
    reflect_str_nn!(def, "bgColor", "bgcolor");
    reflect_str!(def, "background", "background");
});
simple_class!(HtmlTitleElement, "HTMLTitleElement", HtmlElement, |def| {
    def.accessor(
        "text",
        // HTML: the element's child text content (its Text children only).
        |s, n| Ok(s.string(&n.page().dom.borrow().child_text_content(n.id))),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_text_content(n.id, &arg0).js()
        },
    );
});
simple_class!(HtmlMetaElement, "HTMLMetaElement", HtmlElement, |def| {
    reflect_str!(def, "name", "name");
    reflect_str!(def, "content", "content");
    reflect_str!(def, "httpEquiv", "http-equiv");
    reflect_str!(def, "media", "media");
    reflect_str!(def, "scheme", "scheme");
});
simple_class!(HtmlLinkElement, "HTMLLinkElement", HtmlElement, |def| {
    reflect_url!(def, "href", "href");
    reflect_str!(def, "rel", "rel");
    reflect_str!(def, "media", "media");
    reflect_str!(def, "type", "type");
    reflect_enum!(def, "as", "as", LINK_AS);
    reflect_enum!(def, "fetchPriority", "fetchpriority", FETCH_PRIORITY);
    reflect_cors!(def, "crossOrigin", "crossorigin");
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_str!(def, "integrity", "integrity");
    reflect_str!(def, "imageSrcset", "imagesrcset");
    reflect_str!(def, "imageSizes", "imagesizes");
    reflect_str!(def, "hreflang", "hreflang");
    reflect_str!(def, "charset", "charset");
    reflect_str!(def, "rev", "rev");
    reflect_str!(def, "target", "target");
    reflect_bool!(def, "disabled", "disabled");
    reflect_tokens!(def, "relList", "rel");
    reflect_tokens!(def, "sizes", "sizes");
    reflect_tokens!(def, "blocking", "blocking");
    def.getter("sheet", crate::css::element_sheet);
});
/// Shared `<style>` `disabled` accessor: backed by the element's CSS stylesheet flag (LinkStyle).
fn style_sheet_disabled<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.accessor(
        "disabled",
        // pyro: the same flag as its sheet object's `disabled` (one flag per sheet object).
        |s, n| Ok(s.boolean(crate::css::current_sheet_disabled(n.page(), n.id))),
        |_s, n, v| {
            crate::css::set_current_sheet_disabled(n.page(), n.id, v.to_bool());
            Ok(())
        },
    );
}
simple_class!(HtmlStyleElement, "HTMLStyleElement", HtmlElement, |def| {
    reflect_str!(def, "media", "media");
    reflect_str!(def, "type", "type");
    // Not a reflected attribute: its sheet's disabled flag (HTML § 4.2.6; a `<link>`'s is).
    style_sheet_disabled(def);
    reflect_tokens!(def, "blocking", "blocking");
    def.getter("sheet", crate::css::element_sheet);
});
/// `async` of HTMLScriptElement and SVGScriptElement (both use HTML's prepare steps).
fn script_async<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.accessor(
        "async",
        |s, n| {
            // HTML: true when the element is force async (created by script,
            // never given `async = false`) or has an `async` attribute.
            let info = n.page().dom.borrow().script_info(n.id).js()?;
            Ok(s.boolean(info.force_async || info.async_))
        },
        |_s, n, v| {
            // The setter clears force async, then sets or removes the attribute.
            let mut dom = n.page().dom.borrow_mut();
            dom.set_script_force_async(n.id, false).js()?;
            dom.toggle_attribute(n.id, "async", Some(v.to_bool())).js()?;
            Ok(())
        },
    );
}
simple_class!(HtmlScriptElement, "HTMLScriptElement", HtmlElement, |def| {
    reflect_tokens!(def, "blocking", "blocking");
    reflect_enum!(def, "fetchPriority", "fetchpriority", FETCH_PRIORITY);
    // `src` reflects its URL; setting it is a Trusted Types sink (TrustedScriptURL).
    def.pure_accessor_typed("src", pyro_js::GetterResult::String, reflect_url!(@get "src"), |s, n, v| {
        let url = crate::trusted_types::compliant_string(s, n.page(), crate::trusted_types::Kind::ScriptUrl, v, "HTMLScriptElement src", false)?;
        n.page().dom.borrow_mut().set_attribute(n.id, "src", &url).js()
    });
    reflect_str!(def, "type", "type");
    reflect_str!(def, "charset", "charset");
    reflect_cors!(def, "crossOrigin", "crossorigin");
    reflect_str!(def, "integrity", "integrity");
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_str!(def, "event", "event");
    reflect_str!(def, "htmlFor", "for");
    reflect_bool!(def, "defer", "defer");
    reflect_bool!(def, "noModule", "nomodule");
    script_async(def);
    def.accessor(
        "text",
        |s, n| Ok(s.string(&n.page().dom.borrow().script_info(n.id).js()?.inline_text)),
        |s, n, v| {
            let arg0 = crate::trusted_types::compliant_string(s, n.page(), crate::trusted_types::Kind::Script, v, "HTMLScriptElement text", false)?;
            // Trusted Types: the script is trusted with this text ([[ScriptText]]), before
            // the text change that may prepare it.
            let mut dom = n.page().dom.borrow_mut();
            dom.set_script_text(n.id, &arg0);
            dom.set_text_content(n.id, &arg0).js()
        },
    );
    // Trusted Types override these two (TrustedScript sinks that trust the script with the text);
    // `HTMLElement.innerText` and `Node.textContent` called on a script set it untrusted.
    def.accessor("innerText", crate::layout_api::inner_text, crate::layout_api::set_script_inner_text);
    def.accessor(
        "textContent",
        |s, n| {
            let dom = n.page().dom.borrow();
            Ok(dom.text_content_ref(n.id).js()?.map_or(s.null(), |t| s.string(&t)))
        },
        |s, n, v| {
            let text = crate::trusted_types::compliant_string(s, n.page(), crate::trusted_types::Kind::Script, v, "HTMLScriptElement textContent", true)?;
            let mut dom = n.page().dom.borrow_mut();
            dom.set_script_text(n.id, &text);
            dom.set_text_content(n.id, &text).js()
        },
    );
    def.static_method("supports", 1, |s, a| {
        let t = arg_string(&a, 0, "HTMLScriptElement.supports")?;
        Ok(s.boolean(matches!(t.as_str(), "classic" | "module" | "importmap" | "webbundle") || (SPECULATION_RULES_SUPPORTED && t == "speculationrules")))
    });
});
simple_class!(HtmlDivElement, "HTMLDivElement", HtmlElement, |def| {
    reflect_str!(def, "align", "align");
});
simple_class!(HtmlSpanElement, "HTMLSpanElement", HtmlElement);
simple_class!(HtmlParagraphElement, "HTMLParagraphElement", HtmlElement, |def| {
    reflect_str!(def, "align", "align");
});
simple_class!(HtmlHeadingElement, "HTMLHeadingElement", HtmlElement, |def| {
    reflect_str!(def, "align", "align");
});

/// Whether `HTMLScriptElement.supports("speculationrules")` is true: the single support switch of
/// speculation rules (see `pyro-browser/src/speculation_rules.rs`). `prefetch` rules start real
/// prefetches (`pyro-browser/src/prefetch.rs`) and `prerender` rules real prerenders with
/// activation (`pyro-browser/src/prerender.rs`; `document.prerendering` exists), so the answer is
/// true: `supports()` takes one token and cannot say "prefetch only".
pub const SPECULATION_RULES_SUPPORTED: bool = true;

/// URL decomposition shared by `<a>` and `<area>` (HTMLHyperlinkElementUtils).
pub(crate) fn hyperlink_url(dom: &Dom, n: &NodeData, svg: bool) -> JsResult<Option<pyro_net::Url>> {
    let mut href = dom.get_attribute_ns(n.id, None, "href").js()?;
    if svg && href.is_none() {
        href = dom.get_attribute_ns(n.id, Some("http://www.w3.org/1999/xlink"), "href").js()?;
    }
    Ok(href.and_then(|h| pyro_net::Url::parse(&resolve_url(dom, n.id, h)).ok()))
}

fn define_hyperlink_url_parts<C: JsClass<Data = NodeData>, const SVG: bool>(def: &mut ClassDef<C>) {
    def.getter("origin", |s, n| {
        let url = hyperlink_url(&n.page().dom.borrow(), n, SVG)?;
        Ok(s.string(&url.map(|u| quirks::origin(&u)).unwrap_or_default()))
    });
    // A null URL reads as ":" for protocol and "" otherwise, and ignores writes.
    macro_rules! part {
        ($prop:literal, $get:ident, $set:ident, $null:literal) => {
            def.accessor(
                $prop,
                |s, n| {
                    let url = hyperlink_url(&n.page().dom.borrow(), n, SVG)?;
                    Ok(s.string(url.as_ref().map_or($null, |u| quirks::$get(u))))
                },
                |_s, n, v| {
                    let value = dom_string(v)?;
                    let mut dom = n.page().dom.borrow_mut();
                    let Some(mut url) = hyperlink_url(&dom, n, SVG)? else { return Ok(()) };
                    let _ = quirks::$set(&mut url, &value);
                    if SVG && dom.get_attribute_ns(n.id, None, "href").js()?.is_none()
                        && dom.get_attribute_ns(n.id, Some("http://www.w3.org/1999/xlink"), "href").js()?.is_some()
                    {
                        dom.set_attribute_ns(n.id, Some("http://www.w3.org/1999/xlink"), "href", url.as_str()).js()
                    } else {
                        dom.set_attribute_ns(n.id, None, "href", url.as_str()).js()
                    }
                },
            );
        };
    }
    part!("protocol", protocol, set_protocol, ":");
    part!("host", host, set_host, "");
    part!("hostname", hostname, set_hostname, "");
    part!("port", port, set_port, "");
    part!("pathname", pathname, set_pathname, "");
    part!("search", search, set_search, "");
    part!("hash", hash, set_hash, "");
    part!("username", username, set_username, "");
    part!("password", password, set_password, "");
}

fn define_hyperlink<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>, stringifier: bool) {
    reflect_url!(def, "href", "href");
    reflect_str!(def, "target", "target");
    reflect_str!(def, "download", "download");
    reflect_str!(def, "rel", "rel");
    reflect_str!(def, "hreflang", "hreflang");
    reflect_str!(def, "type", "type");
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_usv!(def, "ping", "ping");
    reflect_tokens!(def, "relList", "rel");
    if stringifier {
        def.pure_method("toString", 0, |s, n, _a| {
            let dom = n.page().dom.borrow();
            let href = dom.get_attribute_ns(n.id, None, "href").js()?;
            Ok(s.string(&href.map(|h| resolve_url(&dom, n.id, h)).unwrap_or_default()))
        });
    }
    define_hyperlink_url_parts::<C, false>(def);
}

fn define_interest_invoker<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.accessor(
        "interestForElement",
        |s, n| {
            let target = n.page().dom.borrow().interest_for_element(n.id).js()?;
            node_value(s, n.page(), target)
        },
        |s, n, v| {
            let target = if v.is_nullish() {
                None
            } else {
                let element = s.unwrap::<Element>(v).ok_or_else(|| JsError::Type("Expected an Element".into()))?;
                if !Rc::ptr_eq(&element.page().dom, &n.page().dom) {
                    // Separate DOM stores cannot share a shadow-including ancestor.
                    n.page().dom.borrow_mut().set_attribute_ns(n.id, None, "interestfor", "").js()?;
                    return Ok(());
                }
                Some(element.id)
            };
            n.page().dom.borrow_mut().set_interest_for_element(n.id, target).js()
        },
    );
}

simple_class!(HtmlAnchorElement, "HTMLAnchorElement", HtmlElement, |def| {
    define_interest_invoker(def);
    define_hyperlink(def, true);
    reflect_str!(def, "coords", "coords");
    reflect_str!(def, "charset", "charset");
    reflect_str!(def, "name", "name");
    reflect_str!(def, "rev", "rev");
    reflect_str!(def, "shape", "shape");
    reflect_ulong!(def, "attributionSourceId", "attributionsourceid", 0);
    def.accessor(
        "text",
        |s, n| Ok(s.string(&n.page().dom.borrow().text_content(n.id).js()?.unwrap_or_default())),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_text_content(n.id, &arg0).js()
        },
    );
});
simple_class!(HtmlAreaElement, "HTMLAreaElement", HtmlElement, |def| {
    define_interest_invoker(def);
    define_hyperlink(def, true);
    reflect_str!(def, "alt", "alt");
    reflect_str!(def, "coords", "coords");
    reflect_str!(def, "shape", "shape");
    reflect_bool!(def, "noHref", "nohref");
});
simple_class!(HtmlImageElement, "HTMLImageElement", HtmlElement, |def| {
    // [LegacyFactoryFunction=Image(optional unsigned long width, optional unsigned long height)]
    def.legacy_factory("Image", 0, |s, new_target, a| {
        let (page, el) = create_factory_element(s, "img")?;
        for (i, attr) in [(0, "width"), (1, "height")] {
            if !a.get(i).is_undefined() {
                // `unsigned long`, reflected: values above 2147483647 read and write as 0.
                let v = to_u32(a.get(i))?;
                let v = if v as i64 > MAX_REFLECTED_INT { 0 } else { v };
                page.dom.borrow_mut().set_attribute(el, attr, &v.to_string()).js()?;
            }
        }
        crate::node::wrap_new_node::<Self>(s, &page, el, new_target)
    });
    def.pure_accessor_typed(
        "src",
        pyro_js::GetterResult::String,
        reflect_url!(@get "src"),
        |s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().note_image_source_location(s, n.id);
            n.page().dom.borrow_mut().set_attribute(n.id, "src", &arg0).js()
        },
    );
    reflect_str!(def, "alt", "alt");
    def.accessor(
        "srcset",
        |s, n| Ok(n.page().dom.borrow().get_attribute(n.id, "srcset").js()?.map_or(s.string(""), |v| s.string(v))),
        |s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().note_image_source_location(s, n.id);
            n.page().dom.borrow_mut().set_attribute(n.id, "srcset", &arg0).js()
        },
    );
    reflect_str!(def, "sizes", "sizes");
    reflect_cors!(def, "crossOrigin", "crossorigin");
    reflect_str!(def, "useMap", "usemap");
    reflect_enum!(def, "loading", "loading", LOADING);
    reflect_enum!(def, "decoding", "decoding", DECODING);
    reflect_enum!(def, "fetchPriority", "fetchpriority", FETCH_PRIORITY);
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_bool!(def, "isMap", "ismap");
    reflect_bool!(def, "controls", "controls");
    def.getter("x", |s, n| Ok(s.number(f64::from(img_position(n).0))));
    def.getter("y", |s, n| Ok(s.number(f64::from(img_position(n).1))));
    // HTML: the rendered width and height when the image is being rendered, else (as browsers
    // do) the content attribute when it parses, else the density-corrected natural size, else 0.
    def.accessor("width", |s, n| Ok(s.number(img_dimension(n, true)?)), |_s, n, v| set_ulong(n, "width", to_u32(v)?, 0));
    def.accessor("height", |s, n| Ok(s.number(img_dimension(n, false)?)), |_s, n, v| set_ulong(n, "height", to_u32(v)?, 0));
    reflect_str!(def, "name", "name");
    reflect_url!(def, "lowsrc", "lowsrc");
    reflect_str!(def, "align", "align");
    reflect_ulong!(def, "hspace", "hspace", 0);
    reflect_ulong!(def, "vspace", "vspace", 0);
    reflect_url!(def, "longDesc", "longdesc");
    reflect_str_nn!(def, "border", "border");
    // Natural size from the loaded file's header (no pixel decoding); 0
    // while loading, for broken images and for unparsed formats.
    // `unsigned long`: a density-corrected size below 1 px reads 0.
    // pyro: a source in the list of available images is adopted first (`image_complete`).
    def.getter("naturalWidth", |s, n| Ok(s.number({ n.page().image_complete(n.id); n.page().dom.borrow() }.reported_natural_size(n.id).map_or(0.0, |(w, _)| w.trunc()))));
    def.getter("naturalHeight", |s, n| Ok(s.number({ n.page().image_complete(n.id); n.page().dom.borrow() }.reported_natural_size(n.id).map_or(0.0, |(_, h)| h.trunc()))));
    def.getter("complete", |s, n| {
        let owner = n
            .page()
            .dom
            .borrow()
            .node_document(n.id)
            .ok()
            .and_then(|d| crate::custom::document_page(n.page(), d))
            .unwrap_or_else(|| n.page().clone());
        Ok(s.boolean(owner.image_complete(n.id)))
    });
    def.getter("currentSrc", |s, n| {
        // Between a relevant mutation and the microtask it queued, the current request is the
        // one before the mutation (WPT update-the-image-data/current-request-microtask*.html).
        // An image left with no source is cleared at once, as its update's synchronous steps do
        // (WPT the-img-element/remove-attribute-src.html).
        current_src_checkpoint(n.page(), s);
        let live = live_current_src(n.page(), n.id)?;
        if !live.is_empty() {
            if let Some((_, frozen)) = n.page().current_src.borrow().frozen.get(&n.id) {
                return Ok(s.string(frozen));
            }
        }
        // With no update pending this is the current request's URL: what a mutation made before
        // the next read has to keep showing until its microtask (an image read for the first
        // time after the mutation was frozen at the empty string, where Chrome shows the old one).
        let mut state = n.page().current_src.borrow_mut();
        if !state.frozen.contains_key(&n.id) {
            state.last.insert(n.id, live.clone());
        }
        drop(state);
        Ok(s.string(&live))
    });
    def.promise_method("decode", 0, |s, n, _a| crate::image_decode::decode(s, n.page(), n.id));
});

/// `currentSrc` of `<img>` elements with a relevant mutation whose microtask has not run yet.
#[derive(Default)]
pub(crate) struct CurrentSrcState {
    /// Per image: the generation of its last relevant mutation and the `currentSrc` it had
    /// before the first of the pending ones.
    pub(crate) frozen: rustc_hash::FxHashMap<NodeId, (u64, String)>,
    /// The `currentSrc` each image's last update microtask found.
    last: rustc_hash::FxHashMap<NodeId, String>,
    generation: u64,
}

/// HTML "update the image data" for each relevant mutation of an `<img>` since the last call
/// (`Dom::take_current_src_updates`): `currentSrc` keeps the current request's URL until the
/// microtask the mutation queues runs, which takes the new one unless a later mutation of the
/// same image queued another (that one then does).
pub(crate) fn current_src_checkpoint(page: &Rc<PageDom>, s: &Scope<'_>) {
    let updates = match page.dom.try_borrow_mut() {
        Ok(mut dom) => dom.take_current_src_updates(),
        Err(_) => return,
    };
    if updates.is_empty() {
        return;
    }
    let mut queued = Vec::with_capacity(updates.len());
    {
        let mut state = page.current_src.borrow_mut();
        for id in updates {
            state.generation += 1;
            let generation = state.generation;
            let before = match state.frozen.get(&id) {
                Some((_, before)) => before.clone(),
                None => state.last.get(&id).cloned().unwrap_or_default(),
            };
            state.frozen.insert(id, (generation, before));
            queued.push((id, generation));
        }
    }
    for (id, generation) in queued {
        let weak = Rc::downgrade(page);
        let settle = move |_: &Scope<'_>, _: Value<'_>| {
            let Some(page) = weak.upgrade() else { return };
            let current = page.current_src.borrow().frozen.get(&id).map(|(g, _)| *g);
            if current != Some(generation) {
                return;
            }
            page.current_src.borrow_mut().frozen.remove(&id);
            if let Ok(src) = live_current_src(&page, id) {
                page.current_src.borrow_mut().last.insert(id, src);
            }
        };
        if s.then(s.undefined(), settle, |_, _| {}).is_err() {
            page.current_src.borrow_mut().frozen.remove(&id);
        }
    }
}

/// The URL of the source an `<img>` selects now, resolved: what its current request takes.
fn live_current_src(page: &Rc<PageDom>, id: NodeId) -> JsResult<String> {
    let viewport = page.viewport();
    let dom = page.dom.borrow();
    // The loader's selection when `sizes=auto` took part (it needs the layout the image had
    // when selected): a lazy image, or one whose `sizes` (or a `<picture>` `<source>`'s) says
    // `auto`. Else a `<picture>` parent's matching `<source>`, else `src`.
    let lazy = dom.get_attribute(id, "loading").js()?.is_some_and(|l| l.eq_ignore_ascii_case("lazy"));
    let auto = |el: NodeId| {
        dom.get_attribute(el, "sizes")
            .ok()
            .flatten()
            .is_some_and(|s| s.split(',').next().is_some_and(|f| f.trim().eq_ignore_ascii_case("auto")))
    };
    let in_picture_auto = dom.parent(id).ok().flatten().is_some_and(|p| {
        dom.element(p).is_ok_and(|e| &*e.name.local == "picture")
            && dom
                .children(p)
                .is_ok_and(|mut kids| kids.any(|k| dom.element(k).is_ok_and(|e| &*e.name.local == "source") && auto(k)))
    });
    let stored = if lazy || auto(id) || in_picture_auto { dom.image_source(id).map(str::to_owned) } else { None };
    let picture = stored.or_else(|| dom.picture_source(id, &viewport));
    let selected = picture.as_deref().or(dom.get_attribute(id, "src").js()?);
    // An empty selected source is no request: the current URL stays the empty string
    // (not the document's URL it would resolve to).
    Ok(selected.filter(|v| !v.is_empty()).map(|v| resolve_url(&dom, id, v)).unwrap_or_default())
}

// ----- forms --------------------------------------------------------------------

/// The page whose document `n` is in now (`input::sibling_page_of`), else its wrapper's.
fn popover_page(n: &NodeData) -> Rc<PageDom> {
    crate::input::sibling_page_of(n.page(), n.id).unwrap_or_else(|| n.page().clone())
}

/// The elements that take an unset `autocapitalize`/`autocorrect` from their form owner (HTML
/// "autocapitalize-and-autocorrect inheriting elements").
const AUTOCAPITALIZE_INHERITING: &[&str] = &["button", "fieldset", "input", "output", "select", "textarea"];

/// HTML "own autocapitalization hint" of `el` as its IDL keyword: the `autocapitalize`
/// attribute's state ("off" and "none" are none, "on" and "sentences" sentences, "words",
/// "characters", an invalid value sentences, a missing or empty one the default ""), else for an
/// inheriting element with a form owner the form owner's.
fn autocapitalize_hint(dom: &Dom, el: NodeId) -> &'static str {
    let state = |value: Option<&str>| -> &'static str {
        match value.map(str::to_ascii_lowercase).as_deref() {
            None | Some("") => "",
            Some("off" | "none") => "none",
            Some("words") => "words",
            Some("characters") => "characters",
            Some(_) => "sentences",
        }
    };
    let own = state(dom.get_attribute(el, "autocapitalize").ok().flatten());
    if !own.is_empty() || !is_html(dom, el, AUTOCAPITALIZE_INHERITING) {
        return own;
    }
    match dom.form_owner(el).ok().flatten() {
        Some(form) => state(dom.get_attribute(form, "autocapitalize").ok().flatten()),
        None => "",
    }
}

/// HTML "used autocorrection state" of `el`: off for an input in the URL, E-mail or Password
/// state; else the `autocorrect` attribute's state ("off" is off; "on", empty and invalid values
/// are on), else for an inheriting element with a form owner the form owner's, else on.
fn autocorrect_on(dom: &Dom, el: NodeId) -> bool {
    if is_html(dom, el, &["input"])
        && matches!(dom.input_type(el), Ok(InputType::Url | InputType::Email | InputType::Password))
    {
        return false;
    }
    let state = |value: Option<&str>| value.map(|v| !v.eq_ignore_ascii_case("off"));
    if let Some(on) = state(dom.get_attribute(el, "autocorrect").ok().flatten()) {
        return on;
    }
    if is_html(dom, el, AUTOCAPITALIZE_INHERITING) {
        let form = dom.form_owner(el).ok().flatten();
        if let Some(on) = form.and_then(|f| state(dom.get_attribute(f, "autocorrect").ok().flatten())) {
            return on;
        }
    }
    true
}

fn reflected_association(dom: &Dom, from: NodeId, target: Option<NodeId>) -> Option<NodeId> {
    dom.retarget_node(target?, dom.root_node(from, false).ok()?)
}

fn form_value<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let dom = n.page().dom.borrow();
    let f = reflected_association(&dom, n.id, dom.form_owner(n.id).js()?);
    drop(dom);
    node_value(s, n.page(), f)
}

fn define_labels<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    // HTML: a live NodeList of the element's labels; null for an input in the Hidden state,
    // which is not labelable.
    def.getter("labels", |s, n| {
        let hidden = {
            let dom = n.page().dom.borrow();
            is_html(&dom, n.id, &["input"])
                && dom.get_attribute(n.id, "type").js()?.is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
        };
        if hidden {
            return Ok(s.null());
        }
        Ok(collections::labels(s, n.page(), n.id)?.value())
    });
}

fn define_validation<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.getter("validity", crate::validity::validity_state);
    def.getter("validationMessage", |s, n| Ok(s.string(&crate::validity::message(n.page(), n.id))));
    def.getter("willValidate", |s, n| Ok(s.boolean(crate::validity::will_validate(n.page(), n.id))));
    def.method("checkValidity", 0, |s, n, _a| Ok(s.boolean(crate::validity::check(n.page(), n.id, false))));
    def.method("reportValidity", 0, |s, n, _a| Ok(s.boolean(crate::validity::check(n.page(), n.id, true))));
    def.method("setCustomValidity", 1, |s, n, a| {
        crate::validity::set_custom(n.page(), n.id, arg_string(&a, 0, "setCustomValidity")?);
        Ok(s.undefined())
    });
}

/// A text control's selection: start, end and direction.
fn selection_state(n: &NodeData) -> Option<(u32, u32, Option<bool>)> {
    let dom = n.page().dom.borrow();
    let (start, end) = dom.selection(n.id).ok()?;
    Some((start, end, dom.selection_direction(n.id).ok()?))
}

/// HTML "set the selection range": when the start, end or direction changed,
/// queue an element task that fires `select` (bubbling, not cancelable).
/// Setting the same range again fires nothing.
fn queue_selection_events_if_changed(n: &NodeData, before: Option<(u32, u32, Option<bool>)>) {
    if selection_state(n) != before {
        crate::editing::queue_control_selectionchange(n.page(), n.id);
        crate::input::queue_simple(n.page(), n.id, "select", true, false);
    }
}

fn define_text_selection<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.method("createValueRange", 2, |s, n, a| {
        a.require(2, "createValueRange")?;
        // Unlike the JSC C API's number conversion, the JS unsigned shift
        // rejects BigInt even when an object's primitive conversion returns it.
        const CONVERTER: &str = "lpValueRangeUnsignedLong";
        let holder = crate::worker_scope::module_holder(s, n.page())?;
        let convert = match s.get_hidden(holder, CONVERTER)?.and_then(|v| v.as_object()) {
            Some(convert) => convert,
            None => {
                let convert = s.eval("(value => value >>> 0)", None, 1)?.as_object().expect("conversion function");
                s.set_hidden(holder, CONVERTER, convert.value())?;
                convert
            }
        };
        let start = convert.call(None, &[a.get(0)])?.to_number()? as u32;
        let end = convert.call(None, &[a.get(1)])?.to_number()? as u32;
        let range = n.page().dom.borrow_mut().create_value_range(n.id, start, end).js()?;
        let control = collections::NodeHold::new(n.page(), n.id)?;
        range.hold_control(Box::new(move || drop(control)));
        Ok(s.wrap::<crate::range::OpaqueRange>(range, None)?.value())
    });
    def.accessor(
        "selectionStart",
        |s, n| {
            if !has_selection(n) {
                return Ok(s.null());
            }
            Ok(s.number(n.page().dom.borrow().selection(n.id).js()?.0 as f64))
        },
        |_s, n, v| {
            let st = to_u32(v)?;
            if !has_selection(n) {
                return Err(JsError::dom("InvalidStateError", "The input element's type does not support selection."));
            }
            let before = selection_state(n);
            {
                let mut dom = n.page().dom.borrow_mut();
                let (_, e) = dom.selection(n.id).js()?;
                let direction = dom.selection_direction(n.id).js()?;
                dom.set_selection_range(n.id, st, e.max(st)).js()?;
                dom.set_selection_direction(n.id, direction).js()?;
            }
            queue_selection_events_if_changed(n, before);
            Ok(())
        },
    );
    def.accessor(
        "selectionEnd",
        |s, n| {
            if !has_selection(n) {
                return Ok(s.null());
            }
            Ok(s.number(n.page().dom.borrow().selection(n.id).js()?.1 as f64))
        },
        |_s, n, v| {
            let end = to_u32(v)?;
            if !has_selection(n) {
                return Err(JsError::dom("InvalidStateError", "The input element's type does not support selection."));
            }
            let before = selection_state(n);
            {
                let mut dom = n.page().dom.borrow_mut();
                let (st, _) = dom.selection(n.id).js()?;
                let direction = dom.selection_direction(n.id).js()?;
                dom.set_selection_range(n.id, st, end).js()?;
                dom.set_selection_direction(n.id, direction).js()?;
            }
            queue_selection_events_if_changed(n, before);
            Ok(())
        },
    );
    def.accessor(
        "selectionDirection",
        |s, n| {
            if !has_selection(n) {
                return Ok(s.null());
            }
            Ok(s.string(match n.page().dom.borrow().selection_direction(n.id).js()? {
                Some(true) => "backward",
                Some(false) => "forward",
                None => "none",
            }))
        },
        |_s, n, v| {
            if !has_selection(n) {
                return Err(JsError::dom("InvalidStateError", "The input element's type does not support selection."));
            }
            let direction = selection_direction(&dom_string(v)?);
            let before = selection_state(n);
            n.page().dom.borrow_mut().set_selection_direction(n.id, direction).js()?;
            queue_selection_events_if_changed(n, before);
            Ok(())
        },
    );
    def.method("setSelectionRange", 2, |s, n, a| {
        a.require(2, "setSelectionRange")?;
        let arg0 = to_u32(a.get(0))?;
        let arg1 = to_u32(a.get(1))?;
        let direction = if a.get(2).is_undefined() { None } else { selection_direction(&dom_string(a.get(2))?) };
        if !has_selection(n) {
            return Err(JsError::dom("InvalidStateError", "The input element's type does not support selection."));
        }
        let before = selection_state(n);
        let caret = {
            let mut dom = n.page().dom.borrow_mut();
            dom.set_selection_range(n.id, arg0, arg1).js()?;
            dom.set_selection_direction(n.id, direction).js()?;
            (dom.focused(n.page().document()) == Ok(Some(n.id))).then(|| {
                if direction == Some(true) { arg0.min(arg1) } else { arg0.max(arg1) }
            })
        };
        if let Some(caret) = caret {
            let dom = n.page().dom.borrow();
            n.page().layout.borrow_mut().scroll_control_caret_into_view(&dom, n.id, caret);
        }
        queue_selection_events_if_changed(n, before);
        Ok(s.undefined())
    });
    def.method("select", 0, |s, n, _a| {
        // select() also applies to number inputs, though the selection API
        // does not: Chromium selects their whole value, so the next edit
        // (Playwright fill: select(), then Input.insertText) replaces it.
        // Email too (select() applies to it; the selection attributes do not).
        let number =
            n.page().dom.borrow().input_type(n.id).is_ok_and(|t| matches!(t, InputType::Number | InputType::Email));
        if has_selection(n) || number {
            let before = selection_state(n);
            let mut dom = n.page().dom.borrow_mut();
            let len = pyro_dom::dom::utf16_len(&dom.edit_value(n.id).js()?);
            dom.set_selection_range(n.id, 0, len).js()?;
            drop(dom);
            // Blink's `TextControlElement::select()` then focuses the control (without restoring
            // a cached selection or scrolling to it): the selection shows, with the focus ring.
            let page = n.page();
            page.last_selected_control.set(Some(n.id));
            let doc = page.document();
            if page.dom.borrow().focused(doc).ok().flatten() != Some(n.id) {
                crate::input::focus_element_with_options(page, n.id, true);
                let mut dom = page.dom.borrow_mut();
                dom.set_selection_range(n.id, 0, len).js()?;
            }
            queue_selection_events_if_changed(n, before);
        }
        Ok(s.undefined())
    });
    def.method("setRangeText", 1, |s, n, a| {
        let text = arg_string(&a, 0, "setRangeText")?;
        // The arguments convert (in order) before the type is checked.
        let range = if a.len() >= 2 {
            a.require(3, "setRangeText")?;
            let (start, end) = (to_u32(a.get(1))?, to_u32(a.get(2))?);
            let mode = match a.get(3) {
                v if v.is_undefined() => pyro_dom::forms::RangeMode::Preserve,
                v => match dom_string(v)?.as_str() {
                    "select" => pyro_dom::forms::RangeMode::Select,
                    "start" => pyro_dom::forms::RangeMode::Start,
                    "end" => pyro_dom::forms::RangeMode::End,
                    "preserve" => pyro_dom::forms::RangeMode::Preserve,
                    other => {
                        return Err(JsError::Type(format!(
                            "Failed to execute 'setRangeText': The provided value '{other}' is not a valid enum value of type SelectionMode."
                        ).into()))
                    }
                },
            };
            Some((start, end, mode))
        } else {
            None
        };
        if !has_selection(n) {
            return Err(JsError::dom("InvalidStateError", "The input element's type does not support selection."));
        }
        let (start, end, mode) = match range {
            Some(r) => r,
            None => {
                let (st, en) = n.page().dom.borrow().selection(n.id).js()?;
                (st, en, pyro_dom::forms::RangeMode::Preserve)
            }
        };
        if start > end {
            return Err(JsError::dom("IndexSizeError", "The provided start value is larger than the end value."));
        }
        let before = selection_state(n);
        n.page().dom.borrow_mut().set_range_text(n.id, &text, start, end, mode).js()?;
        queue_selection_events_if_changed(n, before);
        Ok(s.undefined())
    });
}

/// `autocomplete` of `input`, `select` and `textarea`: the attribute's
/// IDL-exposed autofill value on getting, the attribute on setting.
fn define_autocomplete<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.accessor(
        "autocomplete",
        |s, n| {
            let dom = n.page().dom.borrow();
            let anchor = dom.element(n.id).is_ok_and(|e| &*e.name.local == "input")
                && dom.input_type(n.id).is_ok_and(|t| t == InputType::Hidden);
            Ok(s.string(&pyro_dom::forms::autofill_idl_value(dom.get_attribute(n.id, "autocomplete").js()?, anchor)))
        },
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "autocomplete", &arg0).js()
        },
    );
}

/// A `selectionDirection` keyword: backward (`Some(true)`), forward, or
/// "none" for anything else.
fn selection_direction(keyword: &str) -> Option<bool> {
    match keyword {
        "backward" => Some(true),
        "forward" => Some(false),
        _ => None,
    }
}

fn has_selection(n: &NodeData) -> bool {
    let dom = n.page().dom.borrow();
    match dom.element(n.id) {
        Ok(e) if &*e.name.local == "textarea" => true,
        // HTML: the selection APIs apply to text, search, URL, telephone and password inputs, not
        // to email (whose value need not be what is shown).
        Ok(e) if &*e.name.local == "input" => {
            dom.input_type(n.id).map(|t| t.is_textual() && t != InputType::Email).unwrap_or(false)
        }
        _ => false,
    }
}

simple_class!(HtmlInputElement, "HTMLInputElement", HtmlElement, |def| {
    crate::popover::define_popover_invoker(def);
    define_labels(def);
    define_validation(def);
    define_text_selection(def);
    reflect_str!(def, "name", "name");
    reflect_str!(def, "placeholder", "placeholder");
    reflect_str!(def, "min", "min");
    reflect_str!(def, "max", "max");
    reflect_str!(def, "step", "step");
    reflect_str!(def, "pattern", "pattern");
    reflect_str!(def, "accept", "accept");
    reflect_enum!(def, "capture", "capture", CAPTURE);
    reflect_str!(def, "alt", "alt");
    define_autocomplete(def);
    reflect_str!(def, "dirName", "dirname");
    reflect_str!(def, "formTarget", "formtarget");
    reflect_str!(def, "align", "align");
    reflect_ulong!(def, "hspace", "hspace", 0);
    reflect_ulong!(def, "vspace", "vspace", 0);
    reflect_str!(def, "useMap", "usemap");
    reflect_ulong!(def, "hspace", "hspace", 0);
    reflect_ulong!(def, "vspace", "vspace", 0);
    reflect_url!(def, "src", "src");
    reflect_action!(def, "formAction", "formaction");
    reflect_enum!(def, "formEnctype", "formenctype", FORM_ENCTYPE_OVERRIDE);
    reflect_enum!(def, "formMethod", "formmethod", FORM_METHOD_OVERRIDE);
    reflect_bool!(def, "disabled", "disabled");
    reflect_bool!(def, "readOnly", "readonly");
    reflect_bool!(def, "required", "required");
    reflect_bool!(def, "multiple", "multiple");
    reflect_bool!(def, "switch", "switch");
    reflect_bool!(def, "webkitdirectory", "webkitdirectory");
    def.getter("webkitEntries", |s, _n| {
        let arr = s.array(&[])?.value();
        let freeze = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("freeze")?;
        freeze.as_object().expect("Object.freeze").call(None, &[arr])
    });
    reflect_bool!(def, "formNoValidate", "formnovalidate");
    reflect_bool!(def, "alpha", "alpha");
    reflect_enum!(def, "colorSpace", "colorspace", COLOR_SPACE);
    reflect_limited_long!(def, "maxLength", "maxlength");
    reflect_limited_long!(def, "minLength", "minlength");
    reflect_positive_ulong!(def, "size", "size", 20);
    // HTML: `width` and `height` of an `<input type=image>` are an image's (the rendered size, else
    // the attribute, else the natural size, even in contents `content-visibility` skips: WPT
    // css-contain `content-visibility-input-image`); any other type returns 0.
    def.accessor(
        "width",
        |s, n| Ok(s.number(if is_image_input(n) { img_dimension(n, true)? } else { 0.0 })),
        |_s, n, v| set_ulong(n, "width", to_u32(v)?, 0),
    );
    def.accessor(
        "height",
        |s, n| Ok(s.number(if is_image_input(n) { img_dimension(n, false)? } else { 0.0 })),
        |_s, n, v| set_ulong(n, "height", to_u32(v)?, 0),
    );
    def.getter("form", form_value);
    def.accessor(
        "type",
        |s, n| Ok(s.string(n.page().dom.borrow().input_type(n.id).js()?.keyword())),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "type", &arg0).js()
        },
    );
    def.accessor(
        "value",
        |s, n| {
            let dom = n.page().dom.borrow();
            if let Some(u) = dom.value_wtf16(n.id).js()? {
                return Ok(s.string_utf16(u));
            }
            Ok(s.string(&dom.value(n.id).js()?))
        },
        |_s, n, v| {
            let page = n.page();
            match DomText::null_to_empty(v)? {
                DomText::Utf8(arg0) => page.dom.borrow_mut().set_value(n.id, &arg0).js()?,
                DomText::Wtf16(u) => page.dom.borrow_mut().set_value_wtf16(n.id, &u).js()?,
            }
            crate::edit_commands::forget_control_undo(&page, n.id);
            // `value = ''` on a file input empties its selected files too.
            if page.dom.borrow().input_type(n.id).js()? == InputType::File {
                page.clear_input_files(n.id);
            }
            crate::combobox::on_value_changed(&page, n.id);
            Ok(())
        },
    );
    def.accessor(
        "defaultValue",
        |s, n| {
            let dom = n.page().dom.borrow();
            if let Some(u) = dom.get_attribute_wtf16(n.id, "value").js()? {
                return Ok(s.string_utf16(u));
            }
            Ok(s.string(dom.get_attribute(n.id, "value").js()?.unwrap_or("")))
        },
        |_s, n, v| match DomText::from_value(v)? {
            DomText::Utf8(arg0) => n.page().dom.borrow_mut().set_attribute(n.id, "value", &arg0).js(),
            DomText::Wtf16(u) => n.page().dom.borrow_mut().set_attribute_wtf16(n.id, "value", &u).js(),
        },
    );
    def.accessor(
        "checked",
        |s, n| Ok(s.boolean(n.page().dom.borrow().checked_idl(n.id).js()?)),
        |_s, n, v| n.page().dom.borrow_mut().set_checked(n.id, v.to_bool()).js(),
    );
    reflect_bool!(def, "defaultChecked", "checked");
    def.accessor(
        "indeterminate",
        |s, n| Ok(s.boolean(n.page().dom.borrow().control_state(n.id).js()?.is_some_and(|c| c.indeterminate))),
        |_s, n, v| {
            n.page().dom.borrow_mut().control_state_mut(n.id).js()?.indeterminate = v.to_bool();
            Ok(())
        },
    );
    def.accessor(
        "valueAsNumber",
        |s, n| Ok(s.number(n.page().dom.borrow().value_as_number(n.id).js()?)),
        |_s, n, v| {
            let x = v.to_number()?;
            if x.is_infinite() {
                return Err(JsError::Type(
                    "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite."
                        .into(),
                ));
            }
            let page = n.page();
            page.dom.borrow_mut().set_value_as_number(n.id, x).js()?;
            crate::edit_commands::forget_control_undo(&page, n.id);
            Ok(())
        },
    );
    def.accessor(
        "valueAsDate",
        |s, n| {
            let time = n.page().dom.borrow().value_as_date(n.id).js()?;
            match time {
                Some(t) => Ok(s.date(t)?.value()),
                None => Ok(s.null()),
            }
        },
        |_s, n, v| {
            let time = if v.is_null() {
                None
            } else if v.is_date() {
                Some(v.to_number()?)
            } else {
                return Err(JsError::Type(
                    "Failed to set the 'valueAsDate' property on 'HTMLInputElement': The provided value is not a Date."
                        .into(),
                ));
            };
            let page = n.page();
            page.dom.borrow_mut().set_value_as_date(n.id, time).js()?;
            crate::edit_commands::forget_control_undo(&page, n.id);
            Ok(())
        },
    );
    def.accessor("files", crate::file::input_files, crate::file::set_input_files);
    def.getter("list", |s, n| {
        let dom = n.page().dom.borrow();
        let root = dom.root_node(n.id, false).js()?;
        let target = dom.get_attribute(n.id, "list").js()?
            .and_then(|id| dom.get_element_by_id(root, id).ok().flatten())
            .and_then(|host| dom.resolve_reference_target(host).ok().flatten())
            .filter(|&element| is_html(&dom, element, &["datalist"]))
            .and_then(|element| dom.retarget_node(element, root));
        drop(dom);
        node_value(s, n.page(), target)
    });
    def.method("stepUp", 0, |s, n, a| step(s, n, a, true));
    def.method("stepDown", 0, |s, n, a| step(s, n, a, false));
    def.method("showPicker", 0, |s, n, _a| crate::show_picker::input(s, n));
});

/// `stepUp(n)` / `stepDown(n)`.
fn step<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>, up: bool) -> JsResult<Value<'s>> {
    let k = if a.get(0).is_undefined() { 1 } else { to_i32(a.get(0))? };
    n.page().dom.borrow_mut().step_value(n.id, f64::from(k), up).js()?;
    Ok(s.undefined())
}

simple_class!(HtmlTextAreaElement, "HTMLTextAreaElement", HtmlElement, |def| {
    define_labels(def);
    define_validation(def);
    define_text_selection(def);
    reflect_str!(def, "name", "name");
    reflect_str!(def, "placeholder", "placeholder");
    define_autocomplete(def);
    reflect_str!(def, "wrap", "wrap");
    reflect_str!(def, "dirName", "dirname");
    reflect_bool!(def, "disabled", "disabled");
    reflect_bool!(def, "readOnly", "readonly");
    reflect_bool!(def, "required", "required");
    reflect_limited_long!(def, "maxLength", "maxlength");
    reflect_limited_long!(def, "minLength", "minlength");
    reflect_positive_ulong_fallback!(def, "rows", "rows", 2);
    reflect_positive_ulong_fallback!(def, "cols", "cols", 20);
    def.getter("form", form_value);
    def.getter("type", |s, _n| Ok(s.string("textarea")));
    def.accessor(
        "value",
        |s, n| Ok(s.string(&n.page().dom.borrow().value(n.id).js()?)),
        |_s, n, v| {
            let arg0 = null_to_empty(v)?;
            let page = n.page();
            page.dom.borrow_mut().set_value(n.id, &arg0).js()?;
            crate::edit_commands::forget_control_undo(&page, n.id);
            Ok(())
        },
    );
    def.accessor(
        "defaultValue",
        |s, n| Ok(s.string(&n.page().dom.borrow().child_text_content(n.id))),
        |_s, n, v| {
            let value = dom_string(v)?;
            let mut dom = n.page().dom.borrow_mut();
            // HTML specifies string replace all, including for an equal value:
            // the old Text child is replaced and children-changed steps run.
            let doc = dom.node_document(n.id).js()?;
            let child = if value.is_empty() { None } else { Some(dom.create_text(doc, &value).js()?) };
            dom.replace_all(n.id, child).js()
        },
    );
    def.getter("textLength", |s, n| {
        Ok(s.number(pyro_dom::dom::utf16_len(&n.page().dom.borrow().value(n.id).js()?) as f64))
    });
});

simple_class!(HtmlSelectElement, "HTMLSelectElement", HtmlElement, |def| {
    define_labels(def);
    define_validation(def);
    reflect_str!(def, "name", "name");
    define_autocomplete(def);
    crate::popover::define_selected_content_element(def);
    reflect_bool!(def, "disabled", "disabled");
    reflect_bool!(def, "required", "required");
    reflect_bool!(def, "multiple", "multiple");
    reflect_ulong!(def, "size", "size", 0);
    def.getter("form", form_value);
    def.getter("type", |s, n| {
        Ok(s.string(if n.page().dom.borrow().has_attribute(n.id, "multiple").js()? {
            "select-multiple"
        } else {
            "select-one"
        }))
    });
    def.getter("options", |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::Options)?.value()));
    def.getter("selectedOptions", |s, n| {
        Ok(collections::collection(s, n.page(), n.id, CollectionKind::SelectedOptions)?.value())
    });
    def.accessor(
        "length",
        |s, n| {
            let dom = n.page().dom.borrow();
            Ok(s.number(collections::shared_members(n.page(), &dom, n.id, &CollectionKind::Options).len() as f64))
        },
        |_s, n, v| collections::options_set_length(n.page(), n.id, v),
    );
    def.accessor(
        "selectedIndex",
        |s, n| Ok(s.number(n.page().dom.borrow().selected_index(n.id).js()? as f64)),
        |_s, n, v| {
            let arg0 = to_i32(v)?;
            n.page().dom.borrow_mut().set_selected_index(n.id, arg0).js()
        },
    );
    def.accessor(
        "value",
        |s, n| Ok(s.string(&n.page().dom.borrow().value(n.id).js()?)),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_value(n.id, &arg0).js()
        },
    );
    def.pure_method("item", 1, |s, n, a| {
        a.require(1, "HTMLSelectElement.item")?;
        let i = to_u32(a.get(0))? as usize;
        let o = {
            let dom = n.page().dom.borrow();
            collections::shared_members(n.page(), &dom, n.id, &CollectionKind::Options).get(i).copied()
        };
        node_value(s, n.page(), o)
    });
    // Indexed properties make it iterable (Web IDL).
    def.indexed_iterator();
    def.indexed(|s, n, i| {
        let o = {
            let dom = n.page().dom.borrow();
            collections::shared_members(n.page(), &dom, n.id, &CollectionKind::Options).get(i as usize).copied()
        };
        match o {
            Some(o) => Ok(Some(wrap_node(s, n.page(), o)?.value())),
            None => Ok(None),
        }
    });
    def.named_setter(|s, n, name, v| {
        let Some(index) = collections::parse_array_index(name) else {
            return Ok(false);
        };
        collections::options_set_index(s, n.page(), n.id, index, v, "HTMLSelectElement")?;
        Ok(true)
    });
    def.pure_method("namedItem", 1, |s, n, a| {
        let name = arg_string(&a, 0, "HTMLSelectElement.namedItem")?;
        // HTMLCollection's namedItem: the empty string names nothing.
        if name.is_empty() {
            return Ok(s.null());
        }
        let dom = n.page().dom.borrow();
        let opts = collections::shared_members(n.page(), &dom, n.id, &CollectionKind::Options);
        let found = opts.iter().copied().find(|&o| {
            dom.element(o).is_ok_and(|e| e.id() == Some(name.as_str()) || e.attr("name") == Some(name.as_str()))
        });
        drop(dom);
        node_value(s, n.page(), found)
    });
    def.method("add", 1, |s, n, a| {
        collections::options_add(s, n.page(), n.id, a, "HTMLSelectElement")?;
        Ok(s.undefined())
    });
    def.method("remove", 0, |s, n, a| {
        let index = if a.is_empty() { None } else { Some(to_i32(a.get(0))?) };
        let mut dom = n.page().dom.borrow_mut();
        match index {
            None => dom.remove_node(n.id).js()?,
            Some(i) => {
                let opts = dom.select_options(n.id).js()?;
                if let Some(&o) = usize::try_from(i).ok().and_then(|i| opts.get(i)) {
                    dom.remove_node(o).js()?;
                }
            }
        }
        Ok(s.undefined())
    });
    def.method("showPicker", 0, |s, n, _a| crate::show_picker::select(s, n));
});

simple_class!(HtmlOptionElement, "HTMLOptionElement", HtmlElement, |def| {
    // [LegacyFactoryFunction=Option(optional DOMString text = "", optional DOMString value,
    //                               optional boolean defaultSelected = false, optional boolean selected = false)]
    def.legacy_factory("Option", 0, |s, new_target, a| {
        let (page, el) = create_factory_element(s, "option")?;
        let text = if a.get(0).is_undefined() { String::new() } else { dom_string(a.get(0))? };
        let value = if a.get(1).is_undefined() { None } else { Some(dom_string(a.get(1))?) };
        let default_selected = a.get(2).to_bool();
        let selected = a.get(3).to_bool();
        {
            let mut dom = page.dom.borrow_mut();
            if !text.is_empty() {
                dom.set_text_content(el, &text).js()?;
            }
            if let Some(value) = value {
                dom.set_attribute(el, "value", &value).js()?;
            }
            if default_selected {
                dom.set_attribute(el, "selected", "").js()?;
            }
            // The constructor sets the selectedness, not the dirtiness: the
            // option keeps following its `selected` attribute.
            if selected != default_selected {
                dom.set_option_selectedness_clean(el, selected).js()?;
            }
        }
        crate::node::wrap_new_node::<Self>(s, &page, el, new_target)
    });
    reflect_bool!(def, "disabled", "disabled");
    reflect_bool!(def, "defaultSelected", "selected");
    // The form of the option's nearest ancestor select (HTML), else null.
    def.getter("form", |s, n| {
        let dom = n.page().dom.borrow();
        let Some(select) = dom.option_nearest_select(n.id).js()? else { return Ok(s.null()) };
        let f = reflected_association(&dom, n.id, dom.form_owner(select).js()?);
        drop(dom);
        node_value(s, n.page(), f)
    });
    def.accessor(
        "value",
        |s, n| Ok(s.string(&n.page().dom.borrow().option_value(n.id).js()?)),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "value", &arg0).js()
        },
    );
    def.accessor(
        "text",
        |s, n| Ok(s.string(&n.page().dom.borrow().option_text(n.id).js()?)),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_text_content(n.id, &arg0).js()
        },
    );
    def.accessor(
        "label",
        |s, n| {
            let dom = n.page().dom.borrow();
            Ok(s.string(&match dom.get_attribute(n.id, "label").js()? {
                Some(l) => l.to_owned(),
                None => dom.option_text(n.id).js()?,
            }))
        },
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "label", &arg0).js()
        },
    );
    def.accessor(
        "selected",
        |s, n| {
            let dom = n.page().dom.borrow();
            let selected = if let Some(select) = dom.option_single_select(n.id) {
                collections::shared_members(n.page(), &dom, select, &CollectionKind::SelectedOptions).contains(&n.id)
            } else {
                dom.option_selected(n.id).js()?
            };
            Ok(s.boolean(selected))
        },
        |_s, n, v| n.page().dom.borrow_mut().set_option_selected(n.id, v.to_bool()).js(),
    );
    def.getter("index", |s, n| {
        let dom = n.page().dom.borrow();
        let mut p = dom.parent(n.id).js()?;
        while let Some(x) = p {
            if dom.element(x).is_ok_and(|e| &*e.name.local == "select") {
                let idx = collections::collection_member_index(n.page(), &dom, x, &CollectionKind::Options, n.id);
                return Ok(s.number(idx.unwrap_or(0) as f64));
            }
            p = dom.parent(x).js()?;
        }
        Ok(s.number(0.0))
    });
});

simple_class!(HtmlOptGroupElement, "HTMLOptGroupElement", HtmlElement, |def| {
    reflect_bool!(def, "disabled", "disabled");
    reflect_str!(def, "label", "label");
});

simple_class!(HtmlButtonElement, "HTMLButtonElement", HtmlElement, |def| {
    define_interest_invoker(def);
    define_labels(def);
    define_validation(def);
    reflect_str!(def, "name", "name");
    reflect_str!(def, "value", "value");
    reflect_action!(def, "formAction", "formaction");
    reflect_enum!(def, "formEnctype", "formenctype", FORM_ENCTYPE_OVERRIDE);
    reflect_enum!(def, "formMethod", "formmethod", FORM_METHOD_OVERRIDE);
    reflect_str!(def, "formTarget", "formtarget");
    reflect_bool!(def, "disabled", "disabled");
    reflect_bool!(def, "formNoValidate", "formnovalidate");
    def.getter("form", form_value);
    crate::popover::define_popover_invoker(def);
    crate::popover::define_command_invoker(def);
    def.accessor(
        "type",
        |s, n| {
            let dom = n.page().dom.borrow();
            let t = dom.get_attribute(n.id, "type").js()?.map(|t| t.to_ascii_lowercase());
            Ok(s.string(match t.as_deref() {
                Some("reset") => "reset",
                Some("button") => "button",
                // Without a valid type, a `command`/`commandfor` button is a plain button.
                _ if !crate::popover::button_is_submit(&dom, n.id) => "button",
                _ => "submit",
            }))
        },
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "type", &arg0).js()
        },
    );
});

simple_class!(HtmlFormElement, "HTMLFormElement", HtmlElement, |def| {
    reflect_str!(def, "name", "name");
    reflect_str!(def, "target", "target");
    reflect_str!(def, "rel", "rel");
    reflect_tokens!(def, "relList", "rel");
    reflect_enum!(def, "enctype", "enctype", FORM_ENCTYPE);
    reflect_enum!(def, "encoding", "enctype", FORM_ENCTYPE);
    reflect_str!(def, "acceptCharset", "accept-charset");
    reflect_enum!(def, "autocomplete", "autocomplete", FORM_AUTOCOMPLETE);
    reflect_bool!(def, "noValidate", "novalidate");
    reflect_action!(def, "action", "action");
    reflect_enum!(def, "method", "method", FORM_METHOD);
    def.getter(
        "elements",
        |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::FormElements)?.value()),
    );
    def.getter("length", |s, n| {
        let c = collections::collection(s, n.page(), n.id, CollectionKind::FormElements)?;
        c.get_atom("length")
    });
    // A legacy platform object: deleting or writing a supported index or visible name is refused
    // (a TypeError in strict mode code: WPT the-form-element/form-indexed-element).
    def.legacy_platform_object();
    def.indexed(|s, n, i| {
        let c = collections::collection(s, n.page(), n.id, CollectionKind::FormElements)?;
        let v = c.get_index(i)?;
        Ok(if v.is_undefined() { None } else { Some(v) })
    });
    // [LegacyOverrideBuiltIns]: a control named "submit" shadows the method.
    def.named(true, |s, n, name| collections::form_named(s, n.page(), n.id, name));
    def.method("submit", 0, |s, n, _a| {
        crate::input::submit_form(n.page(), n.id, None, false);
        Ok(s.undefined())
    });
    def.method("requestSubmit", 0, |s, n, a| {
        let submitter = crate::node::opt_node_arg(s, a.get(0), "requestSubmit")?;
        if let Some(id) = submitter {
            let dom = n.page().dom.borrow();
            if !crate::form_data::is_submit_button(&dom, id) {
                return Err(JsError::Type("The specified element is not a submit button.".into()));
            }
            if dom.form_owner(id).js()? != Some(n.id) {
                return Err(JsError::dom("NotFoundError", "The submit button is not owned by this form."));
            }
        }
        crate::input::submit_form(n.page(), n.id, submitter, true);
        Ok(s.undefined())
    });
    def.method("reset", 0, |s, n, _a| {
        crate::input::reset_form(n.page(), n.id);
        Ok(s.undefined())
    });
    def.method("checkValidity", 0, |s, n, _a| Ok(s.boolean(crate::validity::check_form(n.page(), n.id, false))));
    def.method("reportValidity", 0, |s, n, _a| Ok(s.boolean(crate::validity::check_form(n.page(), n.id, true))));
});

simple_class!(HtmlLabelElement, "HTMLLabelElement", HtmlElement, |def| {
    reflect_str!(def, "htmlFor", "for");
    def.getter("form", |s, n| {
        let c = labeled_control(&n.page().dom.borrow(), n.id);
        match c {
            Some(c) => {
                let dom = n.page().dom.borrow();
                let f = reflected_association(&dom, n.id, dom.form_owner(c).js()?);
                drop(dom);
                node_value(s, n.page(), f)
            }
            None => Ok(s.null()),
        }
    });
    def.getter("control", |s, n| {
        let dom = n.page().dom.borrow();
        let c = reflected_association(&dom, n.id, labeled_control(&dom, n.id));
        drop(dom);
        node_value(s, n.page(), c)
    });
});

/// The labeled control of a `<label>` (HTML §4.10.4).
pub fn labeled_control(dom: &Dom, label: NodeId) -> Option<NodeId> {
    dom.labeled_control(label).ok().flatten()
}

/// `element.labels`: from the tree scope's index of labels by `for` and the
/// control's ancestors (pyro-dom), not a walk of the document.
pub(crate) fn labels_for(dom: &Dom, control: NodeId) -> Vec<NodeId> {
    dom.labels(control).unwrap_or_default()
}

simple_class!(HtmlFieldSetElement, "HTMLFieldSetElement", HtmlElement, |def| {
    define_validation(def);
    reflect_str!(def, "name", "name");
    reflect_bool!(def, "disabled", "disabled");
    def.getter("form", form_value);
    def.getter("type", |s, _n| Ok(s.string("fieldset")));
    def.getter(
        "elements",
        |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::FormElements)?.value()),
    );
});
simple_class!(HtmlLegendElement, "HTMLLegendElement", HtmlElement, |def| {
    def.getter("form", |s, n| {
        let dom = n.page().dom.borrow();
        let fieldset = dom.parent(n.id).js()?.filter(|&parent| is_html(&dom, parent, &["fieldset"]));
        let owner = match fieldset {
            Some(fieldset) => dom.form_owner(fieldset).js()?,
            None => None,
        };
        let form = reflected_association(&dom, n.id, owner);
        drop(dom);
        node_value(s, n.page(), form)
    });
    reflect_str!(def, "align", "align");
});
simple_class!(HtmlUListElement, "HTMLUListElement", HtmlElement, |def| {
    reflect_bool!(def, "compact", "compact");
    reflect_str!(def, "type", "type");
});
simple_class!(HtmlOListElement, "HTMLOListElement", HtmlElement, |def| {
    reflect_bool!(def, "reversed", "reversed");
    reflect_long!(def, "start", "start", 1);
    reflect_str!(def, "type", "type");
    reflect_bool!(def, "compact", "compact");
});
simple_class!(HtmlLiElement, "HTMLLIElement", HtmlElement, |def| {
    reflect_long!(def, "value", "value", 0);
    reflect_str!(def, "type", "type");
});

// ----- tables ---------------------------------------------------------------------

fn is_html(dom: &Dom, id: NodeId, names: &[&str]) -> bool {
    dom.element(id).is_ok_and(|e| e.is_html() && names.contains(&&*e.name.local))
}

pub(crate) fn table_collection(dom: &Dom, root: NodeId, kind: &CollectionKind) -> Vec<NodeId> {
    let kids = |p: NodeId| dom.element_children(p).map(|i| i.collect::<Vec<_>>()).unwrap_or_default();
    match kind {
        CollectionKind::TableRows => {
            // thead rows, then direct/tbody rows in order, then tfoot rows.
            let mut head = Vec::new();
            let mut body = Vec::new();
            let mut foot = Vec::new();
            for c in kids(root) {
                if is_html(dom, c, &["thead"]) {
                    head.extend(kids(c).into_iter().filter(|&r| is_html(dom, r, &["tr"])));
                } else if is_html(dom, c, &["tfoot"]) {
                    foot.extend(kids(c).into_iter().filter(|&r| is_html(dom, r, &["tr"])));
                } else if is_html(dom, c, &["tbody"]) {
                    body.extend(kids(c).into_iter().filter(|&r| is_html(dom, r, &["tr"])));
                } else if is_html(dom, c, &["tr"]) {
                    body.push(c);
                }
            }
            head.extend(body);
            head.extend(foot);
            head
        }
        CollectionKind::TableBodies => kids(root).into_iter().filter(|&c| is_html(dom, c, &["tbody"])).collect(),
        CollectionKind::SectionRows => kids(root).into_iter().filter(|&c| is_html(dom, c, &["tr"])).collect(),
        CollectionKind::RowCells => kids(root).into_iter().filter(|&c| is_html(dom, c, &["td", "th"])).collect(),
        _ => Vec::new(),
    }
}

fn table_section<'s>(s: &Scope<'s>, n: &NodeData, tag: &str) -> JsResult<Value<'s>> {
    let dom = n.page().dom.borrow();
    let found = dom.element_children(n.id).js()?.find(|&c| is_html(&dom, c, &[tag]));
    drop(dom);
    node_value(s, n.page(), found)
}

/// A "table-created" element: an HTML `tag` element of `parent`'s node document.
fn table_created(dom: &mut Dom, parent: NodeId, tag: &str) -> JsResult<NodeId> {
    let doc = dom.node_document(parent).js()?;
    dom.create_element_ns(doc, Some("http://www.w3.org/1999/xhtml"), tag).js()
}

/// `createCaption()` / `createTHead()` / `createTFoot()`: the table's first
/// `tag` child, created at the place HTML gives it when there is none.
fn table_ensure_child<'s>(s: &Scope<'s>, n: &NodeData, tag: &str) -> JsResult<Value<'s>> {
    let mut dom = n.page().dom.borrow_mut();
    let kids: Vec<NodeId> = dom.element_children(n.id).js()?.collect();
    let el = match kids.iter().copied().find(|&c| is_html(&dom, c, &[tag])) {
        Some(el) => el,
        None => {
            let el = table_created(&mut dom, n.id, tag)?;
            let before = match tag {
                // First child of the table.
                "caption" => dom.first_child(n.id).js()?,
                // Before the first child element that is neither a caption nor a colgroup.
                "thead" => kids.iter().copied().find(|&c| !is_html(&dom, c, &["caption", "colgroup"])),
                // At the end.
                _ => None,
            };
            dom.insert_before(n.id, el, before).js()?;
            el
        }
    };
    drop(dom);
    Ok(wrap_node(s, n.page(), el)?.value())
}

/// The `caption` / `tHead` / `tFoot` setters. A value that is not an `HTMLTableCaptionElement`
/// (caption) or `HTMLTableSectionElement` (thead, tfoot) is a TypeError, a section of another
/// kind a "HierarchyRequestError". Otherwise the table's first `tag` child is removed and the new
/// value inserted where HTML puts it (a caption first, a thead before the first child element
/// that is neither a caption nor a colgroup, a tfoot at the end); the insertion's exception
/// propagates.
fn table_set_child(s: &Scope<'_>, n: &NodeData, v: Value<'_>, tag: &str) -> JsResult<()> {
    let interface = if tag == "caption" { "HTMLTableCaptionElement" } else { "HTMLTableSectionElement" };
    let type_error = || JsError::type_error(format!("The provided value is not of type '{interface}'."));
    let new = if v.is_nullish() { None } else { Some(crate::node::node_arg(s, v, "set").map_err(|_| type_error())?) };
    let mut dom = n.page().dom.borrow_mut();
    if let Some(el) = new {
        let kinds: &[&str] = if tag == "caption" { &["caption"] } else { &["thead", "tbody", "tfoot"] };
        if !is_html(&dom, el, kinds) {
            return Err(type_error());
        }
        if !is_html(&dom, el, &[tag]) {
            return Err(JsError::dom("HierarchyRequestError", format!("The provided element is not a {tag} element.")));
        }
    }
    let old = dom.element_children(n.id).js()?.find(|&c| is_html(&dom, c, &[tag]));
    if let Some(old) = old {
        dom.remove_node(old).js()?;
    }
    let Some(el) = new else { return Ok(()) };
    let before = match tag {
        "caption" => dom.first_child(n.id).js()?,
        "thead" => dom.element_children(n.id).js()?.find(|&c| !is_html(&dom, c, &["caption", "colgroup"])),
        _ => None,
    };
    dom.insert_before(n.id, el, before).js().map(|_| ())
}

/// `deleteCaption()` / `deleteTHead()` / `deleteTFoot()`.
fn table_delete_child(n: &NodeData, tag: &str) -> JsResult<()> {
    let mut dom = n.page().dom.borrow_mut();
    let found = dom.element_children(n.id).js()?.find(|&c| is_html(&dom, c, &[tag]));
    if let Some(el) = found {
        dom.remove_node(el).js()?;
    }
    Ok(())
}

fn last_matching_child(dom: &Dom, parent: NodeId, names: &[&str]) -> Option<NodeId> {
    let mut cur = dom.last_child(parent).ok().flatten();
    while let Some(c) = cur {
        if is_html(dom, c, names) {
            return Some(c);
        }
        cur = dom.prev_sibling(c).ok().flatten();
    }
    None
}

fn last_table_row(dom: &Dom, table: NodeId) -> Option<NodeId> {
    let mut last_tbody_or_row = None;
    let mut last_thead_row = None;
    let mut cur = dom.last_child(table).ok().flatten();
    while let Some(c) = cur {
        if is_html(dom, c, &["tfoot"]) {
            if let Some(tr) = last_matching_child(dom, c, &["tr"]) {
                return Some(tr);
            }
        } else if last_tbody_or_row.is_none() {
            if is_html(dom, c, &["tbody"]) {
                last_tbody_or_row = last_matching_child(dom, c, &["tr"]);
            } else if is_html(dom, c, &["tr"]) {
                last_tbody_or_row = Some(c);
            }
        } else if last_thead_row.is_none() && is_html(dom, c, &["thead"]) {
            last_thead_row = last_matching_child(dom, c, &["tr"]);
        }
        cur = dom.prev_sibling(c).ok().flatten();
    }
    last_tbody_or_row.or(last_thead_row)
}

/// `deleteRow(index)` / `deleteCell(index)` over `members`: -1 removes the
/// last one (nothing when there is none); other indices outside the
/// collection are an "IndexSizeError".
fn delete_member(n: &NodeData, a: &Args<'_>, kind: &CollectionKind, operation: &str) -> JsResult<()> {
    a.require(1, operation)?;
    let index = to_i32(a.get(0))?;
    if index < -1 {
        return Err(index_size_error("index"));
    }
    let mut dom = n.page().dom.borrow_mut();
    let member = if index == -1 {
        match kind {
            CollectionKind::TableRows => last_table_row(&dom, n.id),
            CollectionKind::SectionRows => last_matching_child(&dom, n.id, &["tr"]),
            CollectionKind::RowCells => last_matching_child(&dom, n.id, &["td", "th"]),
            _ => table_collection(&dom, n.id, kind).last().copied(),
        }
    } else {
        let members = table_collection(&dom, n.id, kind);
        Some(*members.get(index as usize).ok_or_else(|| index_size_error("index"))?)
    };
    if let Some(member) = member {
        dom.remove_node(member).js()?;
    }
    Ok(())
}

/// `insertRow(index)` on a section, `insertCell(index)` on a row: a new `tag`
/// child at `index` of the element's `kind` collection.
fn insert_member<'s>(
    s: &Scope<'s>,
    n: &NodeData,
    a: &Args<'_>,
    kind: &CollectionKind,
    tag: &str,
    what: &str,
) -> JsResult<Value<'s>> {
    let raw_index = if a.get(0).is_undefined() { -1 } else { to_i32(a.get(0))? };
    let mut dom = n.page().dom.borrow_mut();
    let before = if raw_index == -1 {
        None
    } else {
        let members = table_collection(&dom, n.id, kind);
        let len = members.len();
        match usize::try_from(raw_index) {
            Ok(i) if i < len => Some(members[i]),
            Ok(i) if i == len => None,
            _ => return Err(index_size_error(what)),
        }
    };
    let el = table_created(&mut dom, n.id, tag)?;
    dom.insert_before(n.id, el, before).js()?;
    drop(dom);
    Ok(wrap_node(s, n.page(), el)?.value())
}

simple_class!(HtmlTableElement, "HTMLTableElement", HtmlElement, |def| {
    def.getter("rows", |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::TableRows)?.value()));
    def.getter("tBodies", |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::TableBodies)?.value()));
    def.accessor("tHead", |s, n| table_section(s, n, "thead"), |s, n, v| table_set_child(s, n, v, "thead"));
    def.accessor("tFoot", |s, n| table_section(s, n, "tfoot"), |s, n, v| table_set_child(s, n, v, "tfoot"));
    def.accessor("caption", |s, n| table_section(s, n, "caption"), |s, n, v| table_set_child(s, n, v, "caption"));
    def.method("createCaption", 0, |s, n, _a| table_ensure_child(s, n, "caption"));
    def.method("deleteCaption", 0, |s, n, _a| table_delete_child(n, "caption").map(|()| s.undefined()));
    def.method("createTHead", 0, |s, n, _a| table_ensure_child(s, n, "thead"));
    def.method("deleteTHead", 0, |s, n, _a| table_delete_child(n, "thead").map(|()| s.undefined()));
    def.method("createTFoot", 0, |s, n, _a| table_ensure_child(s, n, "tfoot"));
    def.method("deleteTFoot", 0, |s, n, _a| table_delete_child(n, "tfoot").map(|()| s.undefined()));
    def.method("createTBody", 0, |s, n, _a| {
        let mut dom = n.page().dom.borrow_mut();
        // After the last tbody child, else at the end of the table.
        let last_body = dom.element_children(n.id).js()?.filter(|&c| is_html(&dom, c, &["tbody"])).last();
        let before = match last_body {
            Some(body) => dom.next_sibling(body).js()?,
            None => None,
        };
        let body = table_created(&mut dom, n.id, "tbody")?;
        dom.insert_before(n.id, body, before).js()?;
        drop(dom);
        Ok(wrap_node(s, n.page(), body)?.value())
    });
    def.method("insertRow", 0, |s, n, a| {
        let raw_index = if a.get(0).is_undefined() { -1 } else { to_i32(a.get(0))? };
        let mut dom = n.page().dom.borrow_mut();
        let (before, last) = if raw_index == -1 {
            (None, last_table_row(&dom, n.id))
        } else {
            let rows = table_collection(&dom, n.id, &CollectionKind::TableRows);
            let before = match usize::try_from(raw_index) {
                Ok(i) if i < rows.len() => Some(rows[i]),
                Ok(i) if i == rows.len() => None,
                _ => return Err(index_size_error("index")),
            };
            (before, rows.last().copied())
        };
        let row = table_created(&mut dom, n.id, "tr")?;
        match (before, last) {
            // Before the row at that index, in that row's parent.
            (Some(before), _) => {
                let parent = dom.parent(before).js()?.unwrap_or(n.id);
                dom.insert_before(parent, row, Some(before)).js()?;
            }
            // At the end of the parent of the last row.
            (None, Some(last)) => {
                let parent = dom.parent(last).js()?.unwrap_or(n.id);
                dom.insert_before(parent, row, None).js()?;
            }
            // No rows: into the last tbody, creating one when there is none.
            (None, None) => {
                let last_body = last_matching_child(&dom, n.id, &["tbody"]);
                let body = match last_body {
                    Some(body) => body,
                    None => {
                        let body = table_created(&mut dom, n.id, "tbody")?;
                        dom.insert_before(n.id, body, None).js()?;
                        body
                    }
                };
                dom.insert_before(body, row, None).js()?;
            }
        }
        drop(dom);
        Ok(wrap_node(s, n.page(), row)?.value())
    });
    def.method("deleteRow", 1, |s, n, a| {
        delete_member(n, &a, &CollectionKind::TableRows, "deleteRow").map(|()| s.undefined())
    });
    reflect_str!(def, "border", "border");
    reflect_str!(def, "width", "width");
    reflect_str!(def, "align", "align");
    reflect_str!(def, "frame", "frame");
    reflect_str!(def, "rules", "rules");
    reflect_str!(def, "summary", "summary");
    reflect_str_nn!(def, "bgColor", "bgcolor");
    reflect_str_nn!(def, "cellPadding", "cellpadding");
    reflect_str_nn!(def, "cellSpacing", "cellspacing");
});
/// The obsolete cell alignment attributes shared by sections, rows, cells and
/// columns.
fn define_cell_alignment<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    reflect_str!(def, "align", "align");
    reflect_str!(def, "ch", "char");
    reflect_str!(def, "chOff", "charoff");
    reflect_str!(def, "vAlign", "valign");
}
simple_class!(HtmlTableSectionElement, "HTMLTableSectionElement", HtmlElement, |def| {
    define_cell_alignment(def);
    def.getter("rows", |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::SectionRows)?.value()));
    def.method("insertRow", 0, |s, n, a| insert_member(s, n, &a, &CollectionKind::SectionRows, "tr", "index"));
    def.method("deleteRow", 1, |s, n, a| {
        delete_member(n, &a, &CollectionKind::SectionRows, "deleteRow").map(|()| s.undefined())
    });
});
simple_class!(HtmlTableRowElement, "HTMLTableRowElement", HtmlElement, |def| {
    define_cell_alignment(def);
    reflect_str_nn!(def, "bgColor", "bgcolor");
    def.getter("cells", |s, n| Ok(collections::collection(s, n.page(), n.id, CollectionKind::RowCells)?.value()));
    def.method("insertCell", 0, |s, n, a| insert_member(s, n, &a, &CollectionKind::RowCells, "td", "index"));
    def.method("deleteCell", 1, |s, n, a| {
        delete_member(n, &a, &CollectionKind::RowCells, "deleteCell").map(|()| s.undefined())
    });

    def.getter("rowIndex", |s, n| {
        let dom = n.page().dom.borrow();
        let mut p = dom.parent(n.id).js()?;
        while let Some(x) = p {
            if is_html(&dom, x, &["table"]) {
                let idx = collections::collection_member_index(n.page(), &dom, x, &CollectionKind::TableRows, n.id);
                return Ok(s.number(idx.map_or(-1.0, |i| i as f64)));
            }
            p = dom.parent(x).js()?;
        }
        Ok(s.number(-1.0))
    });
    def.getter("sectionRowIndex", |s, n| {
        let dom = n.page().dom.borrow();
        // HTML: the index in the parent's `rows` when the parent is a table or a table
        // section, else -1.
        let Some(p) = dom.parent(n.id).js()? else { return Ok(s.number(-1.0)) };
        let kind = if is_html(&dom, p, &["table"]) {
            CollectionKind::TableRows
        } else if is_html(&dom, p, &["thead", "tbody", "tfoot"]) {
            CollectionKind::SectionRows
        } else {
            return Ok(s.number(-1.0));
        };
        let idx = collections::collection_member_index(n.page(), &dom, p, &kind, n.id);
        Ok(s.number(idx.map_or(-1.0, |i| i as f64)))
    });
});
simple_class!(HtmlTableCellElement, "HTMLTableCellElement", HtmlElement, |def| {
    define_cell_alignment(def);
    reflect_clamped_ulong!(def, "colSpan", "colspan", 1, 1, 1000);
    reflect_clamped_ulong!(def, "rowSpan", "rowspan", 1, 0, 65534);
    reflect_str!(def, "headers", "headers");
    reflect_enum!(def, "scope", "scope", CELL_SCOPE);
    reflect_str!(def, "abbr", "abbr");
    reflect_str!(def, "axis", "axis");
    reflect_str!(def, "height", "height");
    reflect_str!(def, "width", "width");
    reflect_bool!(def, "noWrap", "nowrap");
    reflect_str_nn!(def, "bgColor", "bgcolor");
    def.getter("cellIndex", |s, n| {
        let dom = n.page().dom.borrow();
        let Some(p) = dom.parent(n.id).js()? else { return Ok(s.number(-1.0)) };
        if !is_html(&dom, p, &["tr"]) {
            return Ok(s.number(-1.0));
        }
        let idx = collections::collection_member_index(n.page(), &dom, p, &CollectionKind::RowCells, n.id);
        Ok(s.number(idx.map_or(-1.0, |i| i as f64)))
    });
});
simple_class!(HtmlTableCaptionElement, "HTMLTableCaptionElement", HtmlElement, |def| {
    reflect_str!(def, "align", "align");
});
simple_class!(HtmlTableColElement, "HTMLTableColElement", HtmlElement, |def| {
    define_cell_alignment(def);
    reflect_clamped_ulong!(def, "span", "span", 1, 1, 1000);
    reflect_str!(def, "width", "width");
});

// ----- embedded / misc --------------------------------------------------------------

simple_class!(HtmlIFrameElement, "HTMLIFrameElement", HtmlElement, |def| {
    reflect_url!(def, "src", "src");
    // `srcdoc` is a Trusted Types sink ("HTMLIFrameElement srcdoc", TrustedHTML) under the element's node document's policies.
    def.accessor(
        "srcdoc",
        |s, n| Ok(s.string(n.page().dom.borrow().get_attribute(n.id, "srcdoc").js()?.unwrap_or(""))),
        |s, n, v| {
            let doc = n.page().dom.borrow().node_document(n.id).unwrap_or_else(|_| n.page().document());
            let arg0 = crate::trusted_types::compliant_string_in(s, n.page(), doc, crate::trusted_types::Kind::Html, v, "HTMLIFrameElement srcdoc", false)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "srcdoc", &arg0).js()
        },
    );
    reflect_str!(def, "name", "name");
    reflect_str!(def, "allow", "allow");
    // Document Policy: required policy attribute for the frame's nested browsing context.
    reflect_str!(def, "policy", "policy");
    // CSP Embedded Enforcement: the policy the frame's documents must accept.
    reflect_str!(def, "csp", "csp");
    // Connection-Allowlist embedded enforcement: the allowlist the frame's documents must deliver (`pyro-browser` ca_embedded).
    reflect_str!(def, "connectionAllowlist", "connectionallowlist");
    reflect_str!(def, "width", "width");
    reflect_str!(def, "height", "height");
    reflect_enum!(def, "loading", "loading", LOADING);
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_bool!(def, "allowFullscreen", "allowfullscreen");
    // HTML "anonymous iframe": a credentialless frame (`crate::credentialless`).
    reflect_bool!(def, "credentialless", "credentialless");
    reflect_tokens!(def, "sandbox", "sandbox");
    reflect_str!(def, "align", "align");
    reflect_str!(def, "scrolling", "scrolling");
    reflect_str!(def, "frameBorder", "frameborder");
    reflect_url!(def, "longDesc", "longdesc");
    reflect_str_nn!(def, "marginHeight", "marginheight");
    reflect_str_nn!(def, "marginWidth", "marginwidth");
    def.getter("contentDocument", |s, n| {
        if let Some(document) = n.page().frame_document_value(s, n.id)? {
            return Ok(document);
        }
        let doc = n.page().frame_document(n.id);
        node_value(s, n.page(), doc)
    });
    def.method("getSVGDocument", 0, |s, n, _a| svg_document(s, n));
    def.getter("contentWindow", |s, n| {
        // Child browsing contexts are owned by pyro-browser; the hook returns
        // the child window proxy when one exists.
        match n.page().frame_window(s, n.id)? {
            Some(w) => Ok(w),
            None => Ok(s.null()),
        }
    });
});
simple_class!(HtmlTemplateElement, "HTMLTemplateElement", HtmlElement, |def| {
    def.getter("content", |s, n| {
        let c = n.page().dom.borrow().template_contents(n.id).js()?;
        node_value(s, n.page(), c)
    });
    // Declarative partial updates: `htmlFor` reflects `for`, `buffer` reflects `buffer`.
    reflect_str!(def, "htmlFor", "for");
    reflect_bool!(def, "buffer", "buffer");
    def.accessor(
        "shadowRootMode",
        |s, n| {
            let dom = n.page().dom.borrow();
            let value = dom.get_attribute(n.id, "shadowrootmode").js()?.unwrap_or("");
            Ok(s.string(if value.eq_ignore_ascii_case("open") {
                "open"
            } else if value.eq_ignore_ascii_case("closed") {
                "closed"
            } else {
                ""
            }))
        },
        |_s, n, v| {
            let value = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "shadowrootmode", &value).js()
        },
    );
    def.accessor(
        "shadowRootSlotAssignment",
        |s, n| {
            let dom = n.page().dom.borrow();
            let value = dom.get_attribute(n.id, "shadowrootslotassignment").js()?.unwrap_or("");
            Ok(s.string(if value.eq_ignore_ascii_case("manual") { "manual" } else { "named" }))
        },
        |_s, n, v| {
            let value = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "shadowrootslotassignment", &value).js()
        },
    );
    def.accessor(
        "shadowRootReferenceTarget",
        |s, n| Ok(n.page().dom.borrow().get_attribute(n.id, "shadowrootreferencetarget").js()?.map_or(s.null(), |v| s.string(v))),
        |_s, n, v| {
            if v.is_null() || v.is_undefined() {
                n.page().dom.borrow_mut().remove_attribute(n.id, "shadowrootreferencetarget").js()?;
                Ok(())
            } else {
                let target = dom_string(v)?;
                n.page().dom.borrow_mut().set_attribute(n.id, "shadowrootreferencetarget", &target).js()
            }
        },
    );
    reflect_bool!(def, "shadowRootDelegatesFocus", "shadowrootdelegatesfocus");
    reflect_bool!(def, "shadowRootClonable", "shadowrootclonable");
    reflect_bool!(def, "shadowRootSerializable", "shadowrootserializable");
    reflect_str!(def, "shadowRootCustomElementRegistry", "shadowrootcustomelementregistry");
    reflect_str!(def, "shadowRootAdoptedStyleSheets", "shadowrootadoptedstylesheets");
});

fn slot_assigned<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>, elements_only: bool) -> JsResult<Value<'s>> {
    let flatten = match a.get(0).as_object() {
        Some(o) => o.get_atom("flatten")?.to_bool(),
        None => false,
    };
    let nodes = n.page().dom.borrow().assigned_nodes(n.id, flatten).js()?;
    let mut items = Vec::with_capacity(nodes.len());
    for node in nodes {
        if !elements_only || n.page().dom.borrow().node_type(node).js()? == pyro_dom::NodeType::Element {
            items.push(wrap_node(s, n.page(), node)?.value());
        }
    }
    Ok(s.array(&items)?.value())
}
simple_class!(HtmlSlotElement, "HTMLSlotElement", HtmlElement, |def| {
    reflect_str!(def, "name", "name");
    def.method("assignedNodes", 0, |s, n, a| slot_assigned(s, n, a, false));
    def.method("assignedElements", 0, |s, n, a| slot_assigned(s, n, a, true));
    // `assign(...nodes)`: the slot's manually assigned nodes (Elements and Texts).
    def.method("assign", 0, |s, n, a| {
        let mut nodes = Vec::with_capacity(a.len());
        for i in 0..a.len() {
            let node = crate::node::node_arg(s, a.get(i), "HTMLSlotElement.assign")?;
            let kind = n.page().dom.borrow().node_type(node).js()?;
            if !matches!(kind, pyro_dom::NodeType::Element | pyro_dom::NodeType::Text) {
                return Err(JsError::Type(
                    "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type '(Element or Text)'."
                        .into(),
                ));
            }
            nodes.push(node);
        }
        n.page().dom.borrow_mut().slot_assign(n.id, &nodes).js()?;
        Ok(s.undefined())
    });
});
simple_class!(HtmlSelectedContentElement, "HTMLSelectedContentElement", HtmlElement, |_def| {});
simple_class!(HtmlFencedFrameElement, "HTMLFencedFrameElement", HtmlElement, |def| {
    reflect_str!(def, "width", "width");
    reflect_str!(def, "height", "height");
    reflect_str!(def, "allow", "allow");
    def.accessor(
        "config",
        |s, _n| Ok(s.null()),
        |s, _n, v| {
            if !v.is_null() && !v.is_undefined() && s.unwrap::<crate::window::FencedFrameConfig>(v).is_none() {
                return Err(JsError::Type("Failed to set the 'config' property on 'HTMLFencedFrameElement': Failed to convert value to 'FencedFrameConfig'.".into()));
            }
            Ok(())
        },
    );
});
simple_class!(HtmlPersistentWidgetElement, "HTMLPersistentWidgetElement", HtmlElement, |def| {
    reflect_url!(def, "src", "src");
    reflect_str!(def, "name", "name");
    def.method("postMessage", 1, |s, _n, a| {
        a.require(1, "HTMLPersistentWidgetElement.postMessage")?;
        Ok(s.undefined())
    });
});
simple_class!(HtmlCanvasElement, "HTMLCanvasElement", HtmlElement, |def| {
    // HTML-in-Canvas: a paint event in the next frame, and its handler.
    def.method("requestPaint", 0, |s, n, _a| {
        crate::html_in_canvas::request_paint(n.page(), n.id);
        Ok(s.undefined())
    });
    def.method("captureElementImage", 1, |s, n, a| {
        a.require(1, "HTMLCanvasElement.captureElementImage")?;
        let element = crate::html_in_canvas::element_of(s, n.page(), a.get(0))?;
        crate::html_in_canvas::capture(s, n.page(), n.id, element)
    });
    def.method("getElementImageDefaultSize", 1, |s, n, a| {
        a.require(1, "HTMLCanvasElement.getElementImageDefaultSize")?;
        crate::html_in_canvas::default_size(s, n.page(), n.id, a.get(0))
    });
    def.method("getElementTransform", 1, |s, n, a| {
        a.require(1, "HTMLCanvasElement.getElementTransform")?;
        let element = crate::html_in_canvas::element_of(s, n.page(), a.get(0))?;
        crate::html_in_canvas::get_transform(s, n.page(), n.id, element)
    });
    def.method("updateElementGeometry", 2, |s, n, a| {
        a.require(1, "HTMLCanvasElement.updateElementGeometry")?;
        let element = crate::html_in_canvas::geometry_target(s, n.page(), n.id, a.get(0))?;
        crate::html_in_canvas::update_geometry(s, n.page(), n.id, element, a.get(1))?;
        Ok(s.undefined())
    });
    def.method("clearElementGeometry", 1, |s, n, a| {
        a.require(1, "HTMLCanvasElement.clearElementGeometry")?;
        let element = crate::html_in_canvas::geometry_target(s, n.page(), n.id, a.get(0))?;
        crate::html_in_canvas::clear_geometry(n.page(), n.id, element)?;
        Ok(s.undefined())
    });
    reflect_enum!(def, "content", "content", CANVAS_CONTENT);
    def.accessor(
        "onpaint",
        |s, n| crate::target::event_handler(s, &n.target, "paint"),
        |s, n, v| crate::target::set_event_handler(s, &n.target, "paint", v),
    );
    def.accessor(
        "onelementgeometryupdate",
        |s, n| crate::target::event_handler(s, &n.target, "elementgeometryupdate"),
        |s, n, v| crate::target::set_event_handler(s, &n.target, "elementgeometryupdate", v),
    );
    // Setting either dimension clears the bitmap and resets the context.
    def.accessor(
        "width",
        |s, n| Ok(s.number(int_attr(n, "width", 0, 300)?)),
        |s, n, v| {
            let value = to_u32(v)?;
            crate::canvas::ensure_not_placeholder(n.page(), n.id, "width")?;
            set_ulong(n, "width", value, 300)?;
            crate::canvas::canvas_resized(s, n.page(), n.id)
        },
    );
    def.accessor(
        "height",
        |s, n| Ok(s.number(int_attr(n, "height", 0, 150)?)),
        |s, n, v| {
            let value = to_u32(v)?;
            crate::canvas::ensure_not_placeholder(n.page(), n.id, "height")?;
            set_ulong(n, "height", value, 150)?;
            crate::canvas::canvas_resized(s, n.page(), n.id)
        },
    );
    // "2d": a rasterized 2D context (canvas.rs);
    // other context types are unsupported (null).
    def.method("getContext", 1, |s, n, a| {
        let kind = arg_string(&a, 0, "HTMLCanvasElement.getContext")?;
        crate::canvas::get_context(s, n.page(), n.id, &kind, a.get(1))
    });
    // Media Capture from DOM Elements: a MediaStream with one video track following the canvas.
    def.method("captureStream", 0, |s, n, a| {
        let wrapper = node_value(s, n.page(), Some(n.id))?;
        crate::media_stream::stream_helper(s, n.page(), "captureCanvas", &[wrapper, a.get(0)])
    });
    def.method("toDataURL", 0, |s, n, a| crate::canvas::to_data_url(s, n.page(), n.id, a));
    def.method("toBlob", 1, |s, n, a| crate::canvas::to_blob(s, n.page(), n.id, a));
    def.method("transferControlToOffscreen", 0, |s, n, _a| {
        crate::canvas::transfer_control_to_offscreen(s, n.page(), n.id)
    });
});
simple_class!(HtmlMediaElement, "HTMLMediaElement", HtmlElement, |def| {
    reflect_url!(def, "src", "src");
    reflect_bool!(def, "autoplay", "autoplay");
    reflect_bool!(def, "loop", "loop");
    reflect_bool!(def, "controls", "controls");
    reflect_bool!(def, "defaultMuted", "muted");
    reflect_bool!(def, "disableRemotePlayback", "disableremoteplayback");
    reflect_cors!(def, "crossOrigin", "crossorigin");
    reflect_enum!(def, "loading", "loading", LOADING);
    reflect_tokens!(def, "controlsList", "controlslist");
    def.accessor(
        "preload",
        |s, n| {
            if crate::media::has_stream(n.page(), n.id) {
                return Ok(s.string("none"));
            }
            // The empty string is a synonym of "auto"; the missing and invalid
            // value defaults are "metadata", as in Chromium.
            const PRELOAD: EnumAttr =
                EnumAttr { keywords: &["none", "metadata", "auto"], missing: "metadata", invalid: "metadata" };
            let dom = n.page().dom.borrow();
            let value = dom.get_attribute(n.id, "preload").js()?;
            Ok(s.string(if value == Some("") { "auto" } else { PRELOAD.state(value) }))
        },
        |_s, n, v| {
            let value = dom_string(v)?;
            if crate::media::has_stream(n.page(), n.id) {
                return Ok(());
            }
            set_attr(n, "preload", &value)
        },
    );
    crate::media::define(def);
});
simple_class!(HtmlVideoElement, "HTMLVideoElement", HtmlMediaElement, |def| {
    reflect_ulong!(def, "width", "width", 0);
    reflect_ulong!(def, "height", "height", 0);
    reflect_url!(def, "poster", "poster");
    reflect_bool!(def, "playsInline", "playsinline");
    reflect_bool!(def, "disablePictureInPicture", "disablepictureinpicture");
    crate::pip::define_video(def);
    def.getter("videoWidth", |s, n| Ok(s.number(f64::from(crate::media::video_size(n).0))));
    def.getter("videoHeight", |s, n| Ok(s.number(f64::from(crate::media::video_size(n).1))));
    crate::media::define_video(def);
});
simple_class!(HtmlAudioElement, "HTMLAudioElement", HtmlMediaElement, |def| {
    // [LegacyFactoryFunction=Audio(optional DOMString src)]
    def.legacy_factory("Audio", 0, |s, new_target, a| {
        let (page, el) = create_factory_element(s, "audio")?;
        // Converted before the DOM is borrowed: `toString` is page script.
        let src = if a.get(0).is_undefined() { None } else { Some(dom_string(a.get(0))?) };
        {
            let mut dom = page.dom.borrow_mut();
            dom.set_attribute(el, "preload", "auto").js()?;
            if let Some(src) = src {
                dom.set_attribute(el, "src", &src).js()?;
            }
        }
        crate::node::wrap_new_node::<Self>(s, &page, el, new_target)
    });
});
simple_class!(HtmlBrElement, "HTMLBRElement", HtmlElement, |def| {
    reflect_str!(def, "clear", "clear");
});
simple_class!(HtmlHrElement, "HTMLHRElement", HtmlElement, |def| {
    reflect_str!(def, "align", "align");
    reflect_str!(def, "color", "color");
    reflect_bool!(def, "noShade", "noshade");
    reflect_str!(def, "size", "size");
    reflect_str!(def, "width", "width");
});
simple_class!(HtmlPreElement, "HTMLPreElement", HtmlElement, |def| {
    reflect_long!(def, "width", "width", 0);
});
simple_class!(HtmlQuoteElement, "HTMLQuoteElement", HtmlElement, |def| {
    reflect_url!(def, "cite", "cite");
});
simple_class!(HtmlDListElement, "HTMLDListElement", HtmlElement, |def| {
    reflect_bool!(def, "compact", "compact");
});
simple_class!(HtmlDialogElement, "HTMLDialogElement", HtmlElement, |def| {
    reflect_bool!(def, "open", "open");
    def.accessor(
        "returnValue",
        |s, n| Ok(s.string(&n.page().dialog_return(n.id))),
        |_s, n, v| {
            n.page().set_dialog_return(n.id, dom_string(v)?);
            Ok(())
        },
    );
    crate::popover::define_dialog(def);
});

simple_class!(HtmlDetailsElement, "HTMLDetailsElement", HtmlElement, |def| {
    reflect_bool!(def, "open", "open");
    reflect_str!(def, "name", "name");
});
simple_class!(HtmlProgressElement, "HTMLProgressElement", HtmlElement, |def| {
    define_labels(def);
    def.accessor(
        "value",
        |s, n| {
            let max = parsed_attr(n, "max", parse_html_float)?.filter(|&m| m > 0.0).unwrap_or(1.0);
            Ok(s.number(parsed_attr(n, "value", parse_html_float)?.unwrap_or(0.0).clamp(0.0, max)))
        },
        |s, n, v| set_double(s, n, "value", v, false),
    );
    reflect_positive_double!(def, "max", "max", 1.0);
    // HTML: -1 for an indeterminate progress bar (no value attribute), else the current value
    // divided by the maximum.
    def.getter("position", |s, n| {
        if n.page().dom.borrow().get_attribute(n.id, "value").js()?.is_none() {
            return Ok(s.number(-1.0));
        }
        let max = parsed_attr(n, "max", parse_html_float)?.filter(|&m| m > 0.0).unwrap_or(1.0);
        let value = parsed_attr(n, "value", parse_html_float)?.unwrap_or(0.0).clamp(0.0, max);
        Ok(s.number(value / max))
    });
});
simple_class!(HtmlMeterElement, "HTMLMeterElement", HtmlElement, |def| {
    define_labels(def);
    macro_rules! meter {
        ($prop:literal) => {
            def.accessor(
                $prop,
                |s, n| Ok(s.number(meter_value(n, $prop)?)),
                |s, n, v| set_double(s, n, $prop, v, false),
            );
        };
    }
    meter!("value");
    meter!("min");
    meter!("max");
    meter!("low");
    meter!("high");
    meter!("optimum");
});
simple_class!(HtmlOutputElement, "HTMLOutputElement", HtmlElement, |def| {
    define_labels(def);
    define_validation(def);
    reflect_str!(def, "name", "name");
    reflect_tokens!(def, "htmlFor", "for");
    def.getter("form", form_value);
    def.getter("type", |s, _n| Ok(s.string("output")));
    def.accessor(
        "defaultValue",
        |s, n| Ok(s.string(&n.page().dom.borrow().output_default_value(n.id).js()?)),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_output_default_value(n.id, &arg0).js()
        },
    );
    def.accessor(
        "value",
        |s, n| Ok(s.string(&n.page().dom.borrow().text_content(n.id).js()?.unwrap_or_default())),
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_output_value(n.id, &arg0).js()
        },
    );
});
simple_class!(HtmlDataListElement, "HTMLDataListElement", HtmlElement, |def| {
    def.getter("options", |s, n| {
        Ok(collections::collection(s, n.page(), n.id, CollectionKind::TagName("option".into()))?.value())
    });
});
simple_class!(HtmlPictureElement, "HTMLPictureElement", HtmlElement);
simple_class!(HtmlSourceElement, "HTMLSourceElement", HtmlElement, |def| {
    reflect_url!(def, "src", "src");
    reflect_usv!(def, "srcset", "srcset");
    reflect_str!(def, "sizes", "sizes");
    reflect_str!(def, "type", "type");
    reflect_str!(def, "media", "media");
    reflect_ulong!(def, "width", "width", 0);
    reflect_ulong!(def, "height", "height", 0);
});
simple_class!(HtmlTimeElement, "HTMLTimeElement", HtmlElement, |def| {
    reflect_str!(def, "dateTime", "datetime");
});
simple_class!(HtmlDataElement, "HTMLDataElement", HtmlElement, |def| {
    reflect_str!(def, "value", "value");
});
simple_class!(HtmlBaseElement, "HTMLBaseElement", HtmlElement, |def| {
    // Resolved against the fallback base: this element may be the document's base.
    def.accessor(
        "href",
        |s, n| {
            let dom = n.page().dom.borrow();
            let href = dom.get_attribute(n.id, "href").js()?.unwrap_or("");
            let doc = dom.node_document(n.id).js()?;
            let base = pyro_net::Url::parse(dom.document_fallback_base_url(doc).js()?).ok();
            Ok(s.string(&resolve_against(base.as_ref(), href, document_output_encoding(&dom, n.id))))
        },
        |_s, n, v| {
            let arg0 = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute(n.id, "href", &arg0).js()
        },
    );
    reflect_str!(def, "target", "target");
});
simple_class!(HtmlObjectElement, "HTMLObjectElement", HtmlElement, |def| {
    define_validation(def);
    def.getter("form", form_value);
    reflect_url!(def, "data", "data");
    reflect_str!(def, "type", "type");
    reflect_str!(def, "name", "name");
    reflect_str!(def, "useMap", "usemap");
    reflect_str!(def, "width", "width");
    reflect_str!(def, "height", "height");
    reflect_str!(def, "align", "align");
    reflect_str!(def, "archive", "archive");
    reflect_str!(def, "code", "code");
    reflect_bool!(def, "declare", "declare");
    reflect_ulong!(def, "hspace", "hspace", 0);
    reflect_str!(def, "standby", "standby");
    reflect_ulong!(def, "vspace", "vspace", 0);
    reflect_url!(def, "codeBase", "codebase");
    reflect_str!(def, "codeType", "codetype");
    reflect_str_nn!(def, "border", "border");
    def.method("getSVGDocument", 0, |s, n, _a| svg_document(s, n));
    // An object showing a document has a child navigable, as an iframe does (null otherwise).
    def.getter("contentDocument", |s, n| {
        if let Some(document) = n.page().frame_document_value(s, n.id)? {
            return Ok(document);
        }
        let doc = n.page().frame_document(n.id);
        node_value(s, n.page(), doc)
    });
    def.getter("contentWindow", |s, n| match n.page().frame_window(s, n.id)? {
        Some(w) => Ok(w),
        None => Ok(s.null()),
    });
});
simple_class!(HtmlEmbedElement, "HTMLEmbedElement", HtmlElement, |def| {
    reflect_url!(def, "src", "src");
    reflect_str!(def, "type", "type");
    reflect_str!(def, "width", "width");
    reflect_str!(def, "height", "height");
    reflect_str!(def, "align", "align");
    reflect_str!(def, "name", "name");
    def.method("getSVGDocument", 0, |s, n, _a| svg_document(s, n));
});
simple_class!(HtmlMapElement, "HTMLMapElement", HtmlElement, |def| {
    reflect_str!(def, "name", "name");
    def.getter("areas", |s, n| {
        Ok(crate::collections::collection(s, &n.page(), n.id, crate::collections::CollectionKind::MapAreas)?.value())
    });
});
simple_class!(HtmlModElement, "HTMLModElement", HtmlElement, |def| {
    reflect_url!(def, "cite", "cite");
    reflect_str!(def, "dateTime", "datetime");
});
simple_class!(HtmlMenuElement, "HTMLMenuElement", HtmlElement, |def| {
    reflect_bool!(def, "compact", "compact");
});
simple_class!(HtmlMarqueeElement, "HTMLMarqueeElement", HtmlElement, |def| {
    reflect_enum!(def, "behavior", "behavior", MARQUEE_BEHAVIOR);
    reflect_str!(def, "bgColor", "bgcolor");
    reflect_enum!(def, "direction", "direction", MARQUEE_DIRECTION);
    reflect_str!(def, "height", "height");
    reflect_ulong!(def, "hspace", "hspace", 0);
    // HTML: a valid integer greater than 0, else -1 (loop forever); setting accepts -1 or more
    // than 0.
    def.accessor(
        "loop",
        |s, n| {
            let v = parsed_attr(n, "loop", parse_html_int)?.filter(|&v| v > 0);
            Ok(s.number(v.map_or(-1.0, |v| v as f64)))
        },
        |_s, n, v| {
            let x = to_i32(v)?;
            if x != -1 && x <= 0 {
                return Err(index_size_error("loop"));
            }
            set_attr(n, "loop", &x.to_string())
        },
    );
    reflect_ulong!(def, "scrollAmount", "scrollamount", 6);
    reflect_ulong!(def, "scrollDelay", "scrolldelay", 85);
    reflect_bool!(def, "trueSpeed", "truespeed");
    reflect_ulong!(def, "vspace", "vspace", 0);
    reflect_str!(def, "width", "width");
    def.method("start", 0, |s, _n, _a| Ok(s.undefined()));
    def.method("stop", 0, |s, _n, _a| Ok(s.undefined()));
});
simple_class!(HtmlFrameSetElement, "HTMLFrameSetElement", HtmlElement, |def| {
    crate::handlers::define_window_reflecting(def);
    reflect_str!(def, "cols", "cols");
    reflect_str!(def, "rows", "rows");
});
simple_class!(HtmlFrameElement, "HTMLFrameElement", HtmlElement, |def| {
    reflect_str!(def, "name", "name");
    reflect_str!(def, "scrolling", "scrolling");
    reflect_url!(def, "src", "src");
    reflect_str!(def, "frameBorder", "frameborder");
    reflect_url!(def, "longDesc", "longdesc");
    reflect_bool!(def, "noResize", "noresize");
    reflect_str_nn!(def, "marginHeight", "marginheight");
    reflect_str_nn!(def, "marginWidth", "marginwidth");
    // A connected frame has a child navigable, as an iframe does.
    def.getter("contentDocument", |s, n| {
        if let Some(document) = n.page().frame_document_value(s, n.id)? {
            return Ok(document);
        }
        let doc = n.page().frame_document(n.id);
        node_value(s, n.page(), doc)
    });
    def.getter("contentWindow", |s, n| match n.page().frame_window(s, n.id)? {
        Some(w) => Ok(w),
        None => Ok(s.null()),
    });
});
simple_class!(HtmlFontElement, "HTMLFontElement", HtmlElement, |def| {
    reflect_str_nn!(def, "color", "color");
    reflect_str!(def, "face", "face");
    reflect_str!(def, "size", "size");
});
simple_class!(HtmlDirectoryElement, "HTMLDirectoryElement", HtmlElement, |def| {
    reflect_bool!(def, "compact", "compact");
});
simple_class!(HtmlParamElement, "HTMLParamElement", HtmlElement, |def| {
    reflect_str!(def, "name", "name");
    reflect_str!(def, "value", "value");
    reflect_str!(def, "type", "type");
    reflect_str!(def, "valueType", "valuetype");
});
simple_class!(HtmlTrackElement, "HTMLTrackElement", HtmlElement, |def| {
    def.getter("track", |s, n| crate::text_tracks::element_helper(s, n, "elementTrack", &[]));
    def.getter("readyState", |s, n| Ok(s.number(f64::from(crate::media::track_ready_state(n.page(), n.id)))));
    for (name, value) in [("NONE", 0.), ("LOADING", 1.), ("LOADED", 2.), ("ERROR", 3.)] {
        def.constant(name, value);
    }
    reflect_enum!(def, "kind", "kind", TRACK_KIND);
    reflect_url!(def, "src", "src");
    reflect_str!(def, "srclang", "srclang");
    reflect_str!(def, "label", "label");
    reflect_bool!(def, "default", "default");
});
simple_class!(HtmlMenuBarElement, "HTMLMenuBarElement", HtmlElement, |_def| {});
simple_class!(HtmlMenuListElement, "HTMLMenuListElement", HtmlElement, |_def| {});
simple_class!(HtmlSubMenuElement, "HTMLSubMenuElement", HtmlElement, |_def| {});
simple_class!(HtmlMenuItemElement, "HTMLMenuItemElement", HtmlElement, |def| {
    reflect_bool!(def, "disabled", "disabled");
    crate::popover::define_command_invoker(def);
    define_interest_invoker(def);
});
simple_class!(HtmlMenuItemCheckboxElement, "HTMLMenuItemCheckboxElement", HtmlElement, |def| {
    reflect_bool!(def, "disabled", "disabled");
    def.accessor(
        "checked",
        |s, n| Ok(s.boolean(n.page().dom.borrow().checked_idl(n.id).js()?)),
        |_s, n, v| n.page().dom.borrow_mut().set_checked(n.id, v.to_bool()).js(),
    );
    reflect_bool!(def, "defaultChecked", "defaultchecked");
});
simple_class!(HtmlMenuItemRadioElement, "HTMLMenuItemRadioElement", HtmlElement, |def| {
    reflect_bool!(def, "disabled", "disabled");
    def.accessor(
        "checked",
        |s, n| Ok(s.boolean(n.page().dom.borrow().checked_idl(n.id).js()?)),
        |_s, n, v| n.page().dom.borrow_mut().set_checked(n.id, v.to_bool()).js(),
    );
    reflect_bool!(def, "defaultChecked", "defaultchecked");
});

// Permission elements (WICG "Page Embedded Permission Control", tentative): `<geolocation>`,
// `<install>`, `<usermedia>`, `<camera>` and `<microphone>`. Pyro shows no permission prompt: a
// user's click reads the context's permission setting (`permission_element.rs`); the interfaces,
// their reflected attributes and their event handlers are as Chrome exposes them (WPT
// html/semantics/permission-element).

/// The element's own event handler IDL attributes (`ontype`), in the element's handler slots
/// (the content attributes are `handlers::is_handler_attribute`'s permission-element types).
macro_rules! own_handlers {
    ($def:expr, [$($ty:literal),* $(,)?]) => {
        $(
            $def.accessor(
                concat!("on", $ty),
                |s, n| crate::target::event_handler(s, &n.target, $ty),
                |s, n, v| crate::target::set_event_handler(s, &n.target, $ty, v),
            );
        )*
    };
}

/// `setConstraints(optional dictionary constraints = {})`: the dictionary converts (undefined,
/// null or an object); the stream is requested when the user clicks the element.
fn set_constraints<'s>(s: &Scope<'s>, n: &NodeData, a: &Args<'s>, interface: &str) -> JsResult<Value<'s>> {
    let arg = a.get(0);
    if !arg.is_nullish() && !arg.is_object() {
        return Err(JsError::Type(
            format!("Failed to execute 'setConstraints' on '{interface}': The provided value is not of type 'MediaTrackConstraintSet'.").into(),
        ));
    }
    crate::permission_element::set_constraints(n.page(), n.id, s, arg);
    Ok(s.undefined())
}

/// Why a permission element is invalid (`invalidReason`): `permission_element::invalid_reason`.
pub(crate) fn permission_invalid_reason(page: &PageDom, el: NodeId) -> &'static str {
    crate::permission_element::invalid_reason(page, el)
}

/// A permission element became connected (`IframeChange::PermissionElement`): in a task, once
/// its style is known, an element invalid for its style says so with `validationstatuschange`
/// (WPT html/semantics/permission-element parent-mask, parent-image-mask).
pub(crate) fn permission_element_connected(page: &Rc<PageDom>, el: NodeId) {
    crate::permission_element::connected(page, el);
    let p = page.clone();
    page.post_task(Box::new(move || {
        // (What the element looks like and where it is, once laid out, is the first look the
        // cooldown is measured from.)
        crate::permission_element::observe(&p);
        if p.dom.borrow().is_connected(el).unwrap_or(false) {
            let reason = permission_invalid_reason(&p, el);
            if !reason.starts_with("intersection") {
                crate::input::fire_simple(&p, el, "validationstatuschange", false, false);
            }
        }
    }));
}

/// Whether a permission element is valid now: connected, in a secure context, with no
/// `invalidReason`.
fn permission_is_valid(page: &PageDom, el: NodeId) -> bool {
    crate::permission_element::is_valid(page, el)
}

/// InPagePermissionMixin: valid while connected and nothing invalidates it (`invalidReason`),
/// the permission "prompt" (Pyro shows none; a click reads the context's setting).
fn define_in_page_permission<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.getter("isValid", |s, n| Ok(s.boolean(permission_is_valid(n.page(), n.id))));
    def.getter("invalidReason", |s, n| Ok(s.string(permission_invalid_reason(n.page(), n.id))));
    def.getter("initialPermissionStatus", |s, _n| Ok(s.string("prompt")));
    def.getter("permissionStatus", |s, _n| Ok(s.string("prompt")));
    own_handlers!(def, ["promptaction", "promptdismiss", "validationstatuschange"]);
}

simple_class!(HtmlGeolocationElement, "HTMLGeolocationElement", HtmlElement, |def| {
    def.getter("position", |s, _n| Ok(s.null()));
    def.getter("error", |s, _n| Ok(s.null()));
    reflect_bool!(def, "autolocate", "autolocate");
    reflect_bool!(def, "watch", "watch");
    own_handlers!(def, ["location"]);
    define_in_page_permission(def);
});
simple_class!(HtmlInstallElement, "HTMLInstallElement", HtmlElement, |def| {
    reflect_url!(def, "manifest", "manifest");
    reflect_url!(def, "manifestId", "manifestid");
    def.getter("isValid", |s, n| Ok(s.boolean(permission_is_valid(n.page(), n.id))));
    def.getter("invalidReason", |s, n| Ok(s.string(permission_invalid_reason(n.page(), n.id))));
    own_handlers!(def, ["validationstatuschange"]);
});
simple_class!(HtmlUserMediaElement, "HTMLUserMediaElement", HtmlElement, |def| {
    own_handlers!(def, ["stream", "cancel", "error"]);
    def.getter("stream", |s, n| Ok(crate::permission_element::read(n.page(), n.id, s, 0)));
    def.getter("error", |s, n| Ok(crate::permission_element::read(n.page(), n.id, s, 1)));
    def.method("setConstraints", 0, |s, n, a| set_constraints(s, n, &a, "HTMLUserMediaElement"));
});
simple_class!(HtmlCameraElement, "HTMLCameraElement", HtmlElement, |def| {
    def.getter("track", |s, n| Ok(crate::permission_element::read(n.page(), n.id, s, 0)));
    def.getter("error", |s, n| Ok(crate::permission_element::read(n.page(), n.id, s, 1)));
    def.method("setConstraints", 0, |s, n, a| set_constraints(s, n, &a, "HTMLCameraElement"));
    own_handlers!(def, ["track", "error", "cancel"]);
});
simple_class!(HtmlMicrophoneElement, "HTMLMicrophoneElement", HtmlElement, |def| {
    def.getter("track", |s, n| Ok(crate::permission_element::read(n.page(), n.id, s, 0)));
    def.getter("error", |s, n| Ok(crate::permission_element::read(n.page(), n.id, s, 1)));
    def.method("setConstraints", 0, |s, n, a| set_constraints(s, n, &a, "HTMLMicrophoneElement"));
    own_handlers!(def, ["track", "error", "cancel"]);
});

/// The `nonce` IDL attribute of the HTMLOrSVGElement mixin (HTMLElement, SVGElement and
/// MathMLElement).
fn define_nonce<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    // The nonce IDL attribute reads the [[CryptographicNonce]] slot; setting
    // it never touches the content attribute.
    def.accessor(
        "nonce",
        |s, n| {
            let dom = n.page().dom.borrow();
            let attr = dom.get_attribute(n.id, "nonce").js()?;
            if let Some(nonce) = n.page().nonce(n.id, attr) {
                return Ok(s.string(&nonce));
            }
            // Connecting to a document with a header-delivered CSP emptied
            // the attribute: the slot still holds the nonce it had.
            if attr == Some("") {
                if let Some(hidden) = dom.hidden_nonce(n.id) {
                    return Ok(s.string(&n.page().nonce(n.id, Some(hidden)).unwrap_or_else(|| hidden.to_owned())));
                }
            }
            Ok(s.string(attr.unwrap_or("")))
        },
        |_s, n, v| {
            let value = dom_string(v)?;
            let dom = n.page().dom.borrow();
            n.page().set_nonce(n.id, dom.get_attribute(n.id, "nonce").js()?, value);
            Ok(())
        },
    );
}

/// HTMLOrSVGOrMathMLElement reflects both focus attributes in no namespace,
/// and the scoped focusgroup ones: `[SameObject, PutForwards=value]
/// readonly attribute DOMTokenList focusGroup` (`focusgroup`) and the
/// boolean `focusGroupStart` (`focusgroupstart`), as WPT
/// html/interaction/focus/focusgroup/tentative/idl-reflection.html tests.
fn define_focus_attributes<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    reflect_tokens!(def, "focusGroup", "focusgroup");
    def.accessor(
        "focusGroupStart",
        |s, n| Ok(s.boolean(n.page().dom.borrow().get_attribute_ns(n.id, None, "focusgroupstart").js()?.is_some())),
        |_s, n, value| {
            if value.to_bool() {
                // In no namespace, as the getter reads it.
                n.page().dom.borrow_mut().set_attribute_ns(n.id, None, "focusgroupstart", "").js()
            } else {
                n.page().dom.borrow_mut().remove_attribute_ns(n.id, None, "focusgroupstart").js().map(|_| ())
            }
        },
    );
    def.accessor(
        "autofocus",
        |s, n| Ok(s.boolean(n.page().dom.borrow().get_attribute_ns(n.id, None, "autofocus").js()?.is_some())),
        |_s, n, value| {
            let mut dom = n.page().dom.borrow_mut();
            if value.to_bool() {
                dom.set_attribute_local(n.id, &markup5ever::local_name!("autofocus"), "").js()
            } else {
                dom.remove_attribute_ns(n.id, None, "autofocus").js().map(|_| ())
            }
        },
    );
    def.accessor(
        "tabIndex",
        |s, n| Ok(s.number(n.page().dom.borrow().tab_index(n.id).js()? as f64)),
        |_s, n, value| {
            let index = to_i32(value)?;
            n.page().dom.borrow_mut().set_attribute_local(n.id, &markup5ever::local_name!("tabindex"), &index.to_string()).js()
        },
    );
}

pub struct SvgElement;
impl JsClass for SvgElement {
    const NAME: &'static str = "SVGElement";
    type Data = NodeData;
    type Parent = Element;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("className", |s, n| {
            Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &SVG_CLASS)?.value())
        });
        crate::handlers::define_global(def);
        define_nonce(def);
        def.getter("dataset", |s, n| Ok(collections::dataset(s, n.page(), n.id)?.value()));
        // [PutForwards=cssText]
        def.put_forwards("style", |s, n| Ok(crate::css::inline_style(s, n.page(), n.id)?.value()), "cssText");
        // CSS Typed OM: the inline declarations as a StylePropertyMap.
        def.getter("attributeStyleMap", |s, n| {
            let el = crate::node::wrap_node(s, n.page(), n.id)?.value();
            crate::typed_om::attribute_style_map(s, n.page(), el)
        });
        def.getter("ownerSVGElement", |s, n| {
            let owner = svg_owner(&n.page().dom.borrow(), n.id);
            node_value(s, n.page(), owner)
        });
        // The nearest viewport element: an `<svg>` ancestor (as Chrome; `ownerSVGElement`'s answer).
        def.getter("viewportElement", |s, n| {
            let owner = svg_owner(&n.page().dom.borrow(), n.id);
            node_value(s, n.page(), owner)
        });
        def.method("focus", 0, focus_element);
        def.method("blur", 0, |s, n, _a| {
            crate::input::blur_element(n.page(), n.id);
            Ok(s.undefined())
        });
        define_focus_attributes(def);
    }
}
/// MathML Core `MathMLElement`: an element in the MathML namespace, with
/// `HTMLOrSVGElement`, `ElementCSSInlineStyle` and the event handlers.
pub struct MathMlElement;
impl JsClass for MathMlElement {
    const NAME: &'static str = "MathMLElement";
    type Data = NodeData;
    type Parent = Element;
    fn define(def: &mut ClassDef<Self>) {
        crate::handlers::define_global(def);
        define_nonce(def);
        def.getter("dataset", |s, n| Ok(collections::dataset(s, n.page(), n.id)?.value()));
        // [PutForwards=cssText]
        def.put_forwards("style", |s, n| Ok(crate::css::inline_style(s, n.page(), n.id)?.value()), "cssText");
        // CSS Typed OM: the inline declarations as a StylePropertyMap.
        def.getter("attributeStyleMap", |s, n| {
            let el = crate::node::wrap_node(s, n.page(), n.id)?.value();
            crate::typed_om::attribute_style_map(s, n.page(), el)
        });
        define_focus_attributes(def);
        def.method("focus", 0, focus_element);
        def.method("blur", 0, |s, n, _a| {
            crate::input::blur_element(n.page(), n.id);
            Ok(s.undefined())
        });
    }
}
simple_class!(MathMlAnchorElement, "MathMLAnchorElement", MathMlElement, |def| {
    // MathML Core § 3.2.1: MathMLAnchorElement includes HyperlinkElementUtils
    // (no `stringifier` on href, unlike HTMLHyperlinkElementUtils).
    define_hyperlink(def, false);
});
/// The nearest `<svg>` ancestor of an SVG element (SVG 2 `ownerSVGElement`): none for the outermost
/// one, and not through a `foreignObject` or a non-SVG ancestor (an `<svg>` in HTML content is outermost).
fn svg_owner(dom: &Dom, el: NodeId) -> Option<NodeId> {
    let mut p = dom.parent_element(el).ok().flatten();
    while let Some(x) = p {
        let e = dom.element(x).ok()?;
        if e.namespace() != &markup5ever::ns!(svg) {
            return None;
        }
        match &*e.name.local {
            "svg" => return Some(x),
            "foreignObject" => return None,
            _ => {}
        }
        p = dom.parent_element(x).ok().flatten();
    }
    None
}

simple_class!(SvgGraphicsElement, "SVGGraphicsElement", SvgElement, |def| {
    use pyro_dom::svg_string_list::StringListAttribute;
    def.getter("requiredExtensions", |s, n| collections::svg_string_list(s, n, StringListAttribute::RequiredExtensions));
    def.getter("systemLanguage", |s, n| collections::svg_string_list(s, n, StringListAttribute::SystemLanguage));
    // pyro: `transform` (SVG 2 `SVGAnimatedTransformList`, the attribute's list).
    def.getter("transform", |s, n| Ok(collections::animated_transform_list(s, n.page(), n.id, "transform")?.value()));
    // No rasterizer, but geometry is attribute-defined: the user-space box
    // of shapes, paths, text and containers (pyro_dom::svg_geometry).
    def.method("getBBox", 0, |s, n, a| {
        let options = if a.get(0).is_nullish() {
            pyro_dom::svg_geometry::BBoxOptions::default()
        } else {
            let Some(obj) = a.get(0).as_object() else {
                return Err(JsError::Type("Failed to execute 'getBBox' on 'SVGGraphicsElement': parameter 1 is not of type 'SVGBoundingBoxOptions'.".into()));
            };
            let flag = |key: &'static str, default: bool| -> JsResult<bool> {
                let v = obj.get_atom(key)?;
                Ok(if v.is_undefined() { default } else { v.to_bool() })
            };
            pyro_dom::svg_geometry::BBoxOptions {
                fill: flag("fill", true)?,
                stroke: flag("stroke", false)?,
                markers: flag("markers", false)?,
                clipped: flag("clipped", false)?,
            }
        };
        let page = n.page();
        // (What SMIL animation changes, sampled before the layout is borrowed.)
        let animated = collections::SmilGeometry::new(page);
        let rect = {
            let dom = page.dom.borrow();
            let layout = page.layout();
            if layout.style().has_display_none(&dom, n.id) {
                pyro_dom::layout::Rect::default()
            } else {
                // A `text` or `tspan` is the union of its characters' glyph cells from the text layout
                // (`svg_text`: the shaped advances, `x`/`dx`/`text-anchor`/`textLength`), the same
                // numbers `getExtentOfChar` reports.
                let text_rect = if dom.element(n.id).is_ok_and(|e| e.name.ns == markup5ever::ns!(svg) && matches!(&*e.name.local, "text" | "tspan")) {
                    let text = crate::svg_text::layout_of(page, &dom, &layout, n.id);
                    let (from, to) = text.range(n.id);
                    text.bbox(from, to)
                } else {
                    None
                };
                pyro_dom::svg_geometry::bbox_with_options(&dom, &layout, n.id, &animated, options, text_rect)
            }
        };
        crate::canvas::svg_rect_value(s, page, rect)
    });
    // The matrices to the outermost viewport and to the screen (client) space.
    def.method("getCTM", 0, |s, n, _a| {
        let matrix = {
            let page = n.page();
            let animated = collections::SmilGeometry::new(page);
            let dom = page.dom.borrow();
            let layout = page.layout();
            pyro_dom::svg_geometry::ctm_animated(&dom, &layout, n.id, &animated)
        };
        collections::detached_matrix(s, matrix)
    });
    def.method("getScreenCTM", 0, |s, n, _a| {
        let matrix = {
            let page = n.page();
            let animated = collections::SmilGeometry::new(page);
            let dom = page.dom.borrow();
            let layout = page.layout();
            pyro_dom::svg_geometry::screen_ctm_animated(&dom, &layout, n.id, &animated)
        };
        collections::detached_matrix(s, matrix)
    });
});
simple_class!(SvgGElement, "SVGGElement", SvgGraphicsElement);
simple_class!(SvgDefsElement, "SVGDefsElement", SvgGraphicsElement);
simple_class!(SvgSwitchElement, "SVGSwitchElement", SvgGraphicsElement);
// SVG 2 `<desc>`, `<metadata>`, `<title>`, `<mpath>` interfaces.
simple_class!(SvgDescElement, "SVGDescElement", SvgElement);
simple_class!(SvgTitleElement, "SVGTitleElement", SvgElement);
simple_class!(SvgMPathElement, "SVGMPathElement", SvgElement, |def| {
    svg_href(def);
});
// `SVGScriptElement`: `href` (an SVGAnimatedString whose `baseVal` setter is a Trusted Types sink, see `SvgAnimatedString`),
// `type`, `async`, `crossOrigin`, `referrerPolicy`, and `fetchPriority`.
simple_class!(SvgScriptElement, "SVGScriptElement", SvgElement, |def| {
    svg_href(def);
    reflect_str!(def, "type", "type");
    reflect_cors!(def, "crossOrigin", "crossorigin");
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_enum!(def, "fetchPriority", "fetchpriority", FETCH_PRIORITY);
    script_async(def);
});
// SVG 2 `<style>`: `type`, `media`, `title`, `disabled`, and `sheet` (LinkStyle), as HTMLStyleElement's.
simple_class!(SvgStyleElement, "SVGStyleElement", SvgElement, |def| {
    reflect_str!(def, "type", "type");
    reflect_str!(def, "media", "media");
    reflect_str!(def, "title", "title");
    style_sheet_disabled(def);
    def.getter("sheet", crate::css::element_sheet);
});
simple_class!(SvgMetadataElement, "SVGMetadataElement", SvgElement);
fn svg_aspect_ratio<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.getter("preserveAspectRatio", |s, n| collections::animated_aspect(s, n));
}

/// SVGFitToViewBox: `viewBox` (an `SVGAnimatedRect`), with `preserveAspectRatio`.
fn svg_fit_to_view_box<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    svg_aspect_ratio(def);
    svg_view_box(def);
}
fn svg_view_box<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.getter("viewBox", |s, n| Ok(collections::animated_rect(s, n.page(), n.id)?.value()));
}

simple_class!(SvgSymbolElement, "SVGSymbolElement", SvgGraphicsElement, svg_fit_to_view_box);
simple_class!(SvgViewElement, "SVGViewElement", SvgElement, svg_fit_to_view_box);
fn svg_rect_list<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>, enclosure: bool) -> JsResult<Value<'s>> {
    a.require(2, "SVGSVGElement.getIntersectionList")?;
    let rect = svg_rect_argument(a.get(0))?;
    let reference = a.get(1);
    let reference = if reference.is_nullish() {
        None
    } else {
        Some(crate::node::node_arg(s, reference, "SVGSVGElement.getIntersectionList")?)
    };
    let ids = {
        let page = n.page();
        let dom = page.dom.borrow();
        let layout = page.layout();
        pyro_dom::svg_geometry::intersection_list(&dom, &layout, n.id, reference, rect, enclosure)
    };
    Ok(collections::static_node_list(s, n.page(), ids)?.value())
}
fn svg_rect_check<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>, enclosure: bool) -> JsResult<Value<'s>> {
    a.require(2, "SVGSVGElement.checkIntersection")?;
    let element = crate::node::node_arg(s, a.get(0), "SVGSVGElement.checkIntersection")?;
    let rect = svg_rect_argument(a.get(1))?;
    let page = n.page();
    let dom = page.dom.borrow();
    let layout = page.layout();
    Ok(s.boolean(pyro_dom::svg_geometry::check_intersection(&dom, &layout, n.id, element, rect, enclosure)))
}
simple_class!(SvgSvgElement, "SVGSVGElement", SvgGraphicsElement, |def| {
    crate::handlers::define_window_handlers(def);
    svg_fit_to_view_box(def);
    def.pure_method("getElementById", 1, |s, n, a| {
        let r = with_arg_str(&a, 0, "getElementById", |id| n.page().dom.borrow().get_element_by_id(n.id, id).js())?;
        node_value(s, n.page(), r)
    });
    def.method("createSVGRect", 0, |s, _n, _a| collections::detached_rect(s));
    def.pure_method("getElementById", 1, |s, n, a| {
        let r = with_arg_str(&a, 0, "SVGSVGElement.getElementById", |id| n.page().dom.borrow().get_element_by_id(n.id, id).js())?;
        node_value(s, n.page(), r)
    });
    // Hit-testing of graphics against a rectangle in the user space of this element (SVG 1.1).
    def.method("getIntersectionList", 2, |s, n, a| svg_rect_list(s, n, a, false));
    def.method("getEnclosureList", 2, |s, n, a| svg_rect_list(s, n, a, true));
    def.method("checkIntersection", 2, |s, n, a| svg_rect_check(s, n, a, false));
    def.method("checkEnclosure", 2, |s, n, a| svg_rect_check(s, n, a, true));
    // SVG: "unselects any selected objects, including any selections of text strings": the
    // document's selection (Chrome clears the frame's selection, wherever its ranges are).
    def.method("deselectAll", 0, |s, n, _a| {
        crate::editing::clear_selection(n.page());
        Ok(s.undefined())
    });
    def.method("forceRedraw", 0, |s, _n, _a| Ok(s.undefined()));
    def.method("suspendRedraw", 1, |s, _n, a| {
        a.require(1, "SVGSVGElement.suspendRedraw")?;
        Ok(s.number(1.0))
    });
    def.method("unsuspendRedraw", 1, |s, _n, a| {
        a.require(1, "SVGSVGElement.unsuspendRedraw")?;
        Ok(s.undefined())
    });
    def.method("unsuspendRedrawAll", 0, |s, _n, _a| Ok(s.undefined()));
    def.method("createSVGTransform", 0, |s, _n, _a| collections::detached_transform(s, collections::IDENTITY_MATRIX));
    def.method("createSVGTransformFromMatrix", 0, |s, _n, a| {
        let matrix = collections::matrix_init_argument(s, a.get(0))?;
        collections::detached_transform(s, matrix)
    });
    def.method("createSVGMatrix", 0, |s, _n, _a| collections::detached_matrix(s, collections::IDENTITY_MATRIX));
    def.method("createSVGPoint", 0, |s, _, _| collections::detached_point(s, 0.0, 0.0));
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_324)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_327)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    // SVG time control (SVG 1.1 `SVGSVGElement`), of the document's SMIL clock (`smil`).
    def.method("setCurrentTime", 1, |s, n, a| {
        a.require(1, "SVGSVGElement.setCurrentTime")?;
        let seconds = a.get(0).to_number()?;
        if !seconds.is_finite() {
            return Err(JsError::Type(
                "Failed to execute 'setCurrentTime' on 'SVGSVGElement': The provided float value is non-finite.".into(),
            ));
        }
        crate::smil::set_current_time(n.page(), n.id, seconds);
        Ok(s.undefined())
    });
    def.method("getCurrentTime", 0, |s, n, _a| Ok(s.number(crate::smil::current_time(n.page(), n.id))));
    def.method("pauseAnimations", 0, |s, n, _a| {
        crate::smil::set_paused(n.page(), n.id, true);
        Ok(s.undefined())
    });
    def.method("unpauseAnimations", 0, |s, n, _a| {
        crate::smil::set_paused(n.page(), n.id, false);
        Ok(s.undefined())
    });
    def.method("animationsPaused", 0, |s, n, _a| Ok(s.boolean(crate::smil::paused(n.page(), n.id))));
    def.method("createSVGNumber", 0, |s, _n, _a| {
        collections::number_value(s, pyro_dom::svg_point_list::NumberItem::detached(0.0))
    });
    def.method("createSVGAngle", 0, |s, _n, _a| Ok(collections::create_svg_angle(s)?.value()));
    def.method("createSVGLength", 0, |s, n, _a| {
        Ok(collections::create_svg_length(s, n.id)?.value())
    });
    // pyro: the user agent's pan and zoom (SVG 2 `currentTranslate`, `currentScale`), which the
    // renderer applies to the `<svg>`'s content (pyro-dom `SVG_PAN_ATTR`).
    def.getter("currentTranslate", |s, n| {
        collections::current_translate(s, n.page(), n.id)
    });
    def.accessor(
        "currentScale",
        |s, n| Ok(s.number(n.page().dom.borrow().svg_pan(n.id).2 as f32 as f64)),
        |_s, n, v| {
            let scale = v.to_number()?;
            if !scale.is_finite() {
                return Err(JsError::Type("The provided float value is non-finite.".into()));
            }
            let mut dom = n.page().dom.borrow_mut();
            // SVG 2 § 5.1.2: `currentScale` is inert on a non-outermost `<svg>` element
            // (WPT svg/struct/scripted/currentScale-outermost). An `<svg>` inside a
            // `<foreignObject>` has an HTML parent and IS an outermost `<svg>`.
            let outermost = dom
                .parent_element(n.id)
                .ok()
                .flatten()
                .map_or(true, |p| dom.element(p).map_or(true, |e| e.name.ns != markup5ever::ns!(svg)));
            if !outermost {
                return Ok(());
            }
            let (tx, ty, _) = dom.svg_pan(n.id);
            dom.set_svg_pan(n.id, (tx, ty, scale as f32 as f64));
            Ok(())
        },
    );
});
// SVG 2 `<length>` attributes as `SVGAnimatedLength`s (`collections::SvgLengthAttr`: the attribute,
// its initial value and the direction its percentages resolve in).
static LEN_300: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x", initial: "0%", dir: collections::SvgLengthDir::Width, slot: 300 };
static LEN_303: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y", initial: "0%", dir: collections::SvgLengthDir::Height, slot: 303 };
static LEN_306: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "width", initial: "100%", dir: collections::SvgLengthDir::Width, slot: 306 };
static LEN_309: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "height", initial: "100%", dir: collections::SvgLengthDir::Height, slot: 309 };
static LEN_312: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x", initial: "-10%", dir: collections::SvgLengthDir::Width, slot: 312 };
static LEN_315: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y", initial: "-10%", dir: collections::SvgLengthDir::Height, slot: 315 };
static LEN_318: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "width", initial: "120%", dir: collections::SvgLengthDir::Width, slot: 318 };
static LEN_321: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "height", initial: "120%", dir: collections::SvgLengthDir::Height, slot: 321 };
static LEN_324: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x", initial: "0", dir: collections::SvgLengthDir::Width, slot: 324 };
static LEN_327: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y", initial: "0", dir: collections::SvgLengthDir::Height, slot: 327 };
static LEN_330: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "width", initial: "0", dir: collections::SvgLengthDir::Width, slot: 330 };
static LEN_333: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "height", initial: "0", dir: collections::SvgLengthDir::Height, slot: 333 };
static LEN_336: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x1", initial: "0%", dir: collections::SvgLengthDir::Width, slot: 336 };
static LEN_339: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y1", initial: "0%", dir: collections::SvgLengthDir::Height, slot: 339 };
static LEN_342: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x2", initial: "100%", dir: collections::SvgLengthDir::Width, slot: 342 };
static LEN_345: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y2", initial: "0%", dir: collections::SvgLengthDir::Height, slot: 345 };
static LEN_348: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "cx", initial: "50%", dir: collections::SvgLengthDir::Width, slot: 348 };
static LEN_351: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "cy", initial: "50%", dir: collections::SvgLengthDir::Height, slot: 351 };
static LEN_354: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "r", initial: "50%", dir: collections::SvgLengthDir::Other, slot: 354 };
static LEN_357: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "fx", initial: "50%", dir: collections::SvgLengthDir::Width, slot: 357 };
static LEN_360: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "fy", initial: "50%", dir: collections::SvgLengthDir::Height, slot: 360 };
static LEN_363: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "fr", initial: "0%", dir: collections::SvgLengthDir::Other, slot: 363 };
static LEN_366: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "refX", initial: "0", dir: collections::SvgLengthDir::Width, slot: 366 };
static LEN_369: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "refY", initial: "0", dir: collections::SvgLengthDir::Height, slot: 369 };
static LEN_372: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "markerWidth", initial: "3", dir: collections::SvgLengthDir::Width, slot: 372 };
static LEN_375: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "markerHeight", initial: "3", dir: collections::SvgLengthDir::Height, slot: 375 };
static LEN_378: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "width", initial: "auto", dir: collections::SvgLengthDir::Width, slot: 378 };
static LEN_381: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "height", initial: "auto", dir: collections::SvgLengthDir::Height, slot: 381 };
static LEN_384: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "rx", initial: "0", dir: collections::SvgLengthDir::Width, slot: 384 };
static LEN_387: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "ry", initial: "0", dir: collections::SvgLengthDir::Height, slot: 387 };
static LEN_390: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "cx", initial: "0", dir: collections::SvgLengthDir::Width, slot: 390 };
static LEN_393: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "cy", initial: "0", dir: collections::SvgLengthDir::Height, slot: 393 };
static LEN_396: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "r", initial: "0", dir: collections::SvgLengthDir::Other, slot: 396 };
static LEN_399: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x1", initial: "0", dir: collections::SvgLengthDir::Width, slot: 399 };
static LEN_402: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y1", initial: "0", dir: collections::SvgLengthDir::Height, slot: 402 };
static LEN_405: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "x2", initial: "0", dir: collections::SvgLengthDir::Width, slot: 405 };
static LEN_408: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "y2", initial: "0", dir: collections::SvgLengthDir::Height, slot: 408 };

fn svg_href<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.getter("href", |s, n| {
        Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &SVG_HREF)?.value())
    });
}

static SVG_CLASS: collections::SvgAttr = collections::SvgAttr { attrs: &["class"], part: collections::SvgPart::Whole, initial: 0.0, slot: 420 };
static LINK_TARGET: collections::SvgAttr = collections::SvgAttr { attrs: &["target"], part: collections::SvgPart::Whole, initial: 0.0, slot: 431 };
static PATH_LENGTH: collections::SvgAttr = collections::SvgAttr { attrs: &["pathLength"], part: collections::SvgPart::Whole, initial: 0.0, slot: 421 };
static STOP_OFFSET: collections::SvgAttr = collections::SvgAttr { attrs: &["offset"], part: collections::SvgPart::NumberOrPercentage, initial: 0.0, slot: 422 };

simple_class!(SvgGeometryElement, "SVGGeometryElement", SvgGraphicsElement, |def| {
    def.method("getTotalLength", 0, |s, n, _| {
        Ok(s.number(pyro_dom::svg_geometry::total_length(&n.page().dom.borrow(), &n.page().layout(), n.id) as f32 as f64))
    });
    def.method("getPointAtLength", 1, |s, n, args| {
        args.require(1, "SVGGeometryElement.getPointAtLength")?;
        let distance = args.get(0).to_number()? as f32;
        if !distance.is_finite() {
            return Err(JsError::Type("The distance must be a finite float.".into()));
        }
        let point = pyro_dom::svg_geometry::point_at_length(&n.page().dom.borrow(), &n.page().layout(), n.id, f64::from(distance))
            .ok_or_else(|| JsError::dom("InvalidStateError", "The element has no path to measure."))?;
        collections::detached_point(s, point.x, point.y)
    });
    def.getter("pathLength", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &PATH_LENGTH)?.value()));
    // `optional DOMPointInit point = {}`: a point whose coordinates are not finite is in nothing.
    def.method("isPointInFill", 0, |s, n, args| {
        let Some((x, y)) = dom_point_init(args.get(0))? else { return Ok(s.boolean(false)) };
        let page = n.page();
        let dom = page.dom.borrow();
        let layout = page.layout();
        Ok(s.boolean(pyro_dom::svg_geometry::is_point_in_fill(&dom, &layout, n.id, x, y)))
    });
    def.method("isPointInStroke", 0, |s, n, args| {
        let Some((x, y)) = dom_point_init(args.get(0))? else { return Ok(s.boolean(false)) };
        let page = n.page();
        let dom = page.dom.borrow();
        let layout = page.layout();
        Ok(s.boolean(pyro_dom::svg_geometry::is_point_in_stroke(&dom, &layout, n.id, x, y)))
    });
});
/// A `DOMPointInit` (`x` and `y` default to 0; `null` and `undefined` are `{}`): its coordinates, None
/// when either is not finite.
fn dom_point_init(value: Value<'_>) -> JsResult<Option<(f64, f64)>> {
    if value.is_nullish() {
        return Ok(Some((0.0, 0.0)));
    }
    let Some(init) = value.as_object() else {
        return Err(JsError::Type("The provided value is not of type 'DOMPointInit'.".into()));
    };
    let coordinate = |name: &'static str| -> JsResult<f64> {
        let v = init.get_atom(name)?;
        if v.is_undefined() { Ok(0.0) } else { v.to_number() }
    };
    let (x, y) = (coordinate("x")?, coordinate("y")?);
    Ok((x.is_finite() && y.is_finite()).then_some((x, y)))
}
/// The `x`, `y`, `width` and `height` of an `SVGRect` argument (TypeError for a non-object).
fn svg_rect_argument(value: Value<'_>) -> JsResult<pyro_dom::layout::Rect> {
    let Some(rect) = value.as_object() else {
        return Err(JsError::Type("The provided value is not of type 'SVGRect'.".into()));
    };
    let n = |name: &'static str| -> JsResult<f64> { rect.get_atom(name)?.to_number() };
    Ok(pyro_dom::layout::Rect { x: n("x")?, y: n("y")?, width: n("width")?, height: n("height")? })
}
/// An `SVGPathSegment` dictionary as a fresh plain object (`getPathData`, `getPathSegmentAtLength`);
/// the values are `float`s.
fn svg_path_segment_object<'s>(s: &Scope<'s>, segment: &pyro_dom::svg_geometry::PathSeg) -> JsResult<Value<'s>> {
    let object = s.object();
    object.set_atom("type", s.string(&segment.cmd.to_string()))?;
    let values: Vec<Value<'s>> = segment.values.iter().map(|&v| s.number(f64::from(v as f32))).collect();
    object.set_atom("values", s.array(&values)?.value())?;
    Ok(object.value())
}
/// The `d` content attribute of a path (not the CSS `d` property, nor an animated value).
fn svg_path_attribute_data(n: &NodeData) -> Vec<pyro_dom::svg_geometry::PathSeg> {
    let page = n.page();
    let dom = page.dom.borrow();
    let d = dom.get_attribute(n.id, "d").ok().flatten().unwrap_or_default();
    pyro_dom::svg_geometry::parse_path_data(&d)
}
/// One `SVGPathSegment` of `setPathData`'s sequence (WebIDL dictionary conversion: a required
/// `DOMString type`, then a required `sequence<unrestricted float> values`).
fn svg_path_segment_from_js(s: &Scope<'_>, value: Value<'_>) -> JsResult<pyro_dom::svg_geometry::PathSeg> {
    let Some(object) = value.as_object() else {
        return Err(JsError::Type("Failed to execute 'setPathData' on 'SVGPathElement': The provided value is not of type 'SVGPathSegment'.".into()));
    };
    let missing = |member: &str| JsError::Type(format!("Failed to execute 'setPathData' on 'SVGPathElement': Failed to read the '{member}' property from 'SVGPathSegment': Required member is undefined.").into());
    let kind = object.get_atom("type")?;
    if kind.is_undefined() {
        return Err(missing("type"));
    }
    let kind = dom_string(kind)?;
    let values = object.get_atom("values")?;
    if values.is_undefined() {
        return Err(missing("values"));
    }
    let list = s.sequence(values, "SVGPathSegment.values")?;
    let len = list.get_atom("length")?.to_number()? as u32;
    let mut numbers = Vec::with_capacity(len as usize);
    for i in 0..len {
        // `unrestricted float`: ToNumber, then the nearest float (NaN and infinities allowed).
        numbers.push(f64::from(list.get_index(i)?.to_number()? as f32));
    }
    // A type that is not exactly one command letter can never be valid; keep it as a marker the
    // validation drops (a NUL is no command).
    let mut chars = kind.chars();
    let cmd = match (chars.next(), chars.next()) {
        (Some(c), None) => c,
        _ => '\0',
    };
    Ok(pyro_dom::svg_geometry::PathSeg { cmd, values: numbers })
}
simple_class!(SvgPathElement, "SVGPathElement", SvgGeometryElement, |def| {
    // SVG Paths (https://svgwg.org/specs/paths/#InterfaceSVGPathData). They read the `d` content
    // attribute, as `getAttribute("d")` does: not the CSS `d` property and not an animated value.
    def.method("getPathData", 0, |s, n, args| {
        let options = args.get(0);
        // SVGPathDataSettings { boolean normalize = false }.
        let normalize = if options.is_nullish() {
            false
        } else if let Some(options) = options.as_object() {
            options.get_atom("normalize")?.to_bool()
        } else {
            return Err(JsError::Type("Failed to execute 'getPathData' on 'SVGPathElement': The provided value is not of type 'SVGPathDataSettings'.".into()));
        };
        let mut segments = svg_path_attribute_data(n);
        if normalize {
            segments = pyro_dom::svg_geometry::normalize_path_data(&segments);
        }
        let items = segments.iter().map(|segment| svg_path_segment_object(s, segment)).collect::<JsResult<Vec<_>>>()?;
        Ok(s.array(&items)?.value())
    });
    def.method("setPathData", 1, |s, n, args| {
        args.require(1, "SVGPathElement.setPathData")?;
        // The whole sequence is converted (observably, in order) before any segment is judged.
        let converted = s.convert_sequence(args.get(0), "SVGPathElement.setPathData", svg_path_segment_from_js)?;
        // Valid-prefix semantics: the first invalid segment (not a command, the wrong number of
        // values, a value that is not finite, or a first segment that is no moveto) and all that
        // follow are dropped. An arc's flags are booleans.
        let mut valid = Vec::with_capacity(converted.len());
        for mut segment in converted {
            let fits = pyro_dom::svg_geometry::path_command_arity(segment.cmd) == Some(segment.values.len())
                && segment.values.iter().all(|v| v.is_finite())
                && (!valid.is_empty() || segment.cmd.eq_ignore_ascii_case(&'m'));
            if !fits {
                break;
            }
            if segment.cmd.eq_ignore_ascii_case(&'a') {
                for flag in &mut segment.values[3..5] {
                    *flag = if *flag != 0.0 { 1.0 } else { 0.0 };
                }
            }
            valid.push(segment);
        }
        let page = n.page();
        // The same mutation as setAttribute("d", ...) / removeAttribute("d"): an empty path has no attribute.
        if valid.is_empty() {
            page.dom.borrow_mut().remove_attribute(n.id, "d").js()?;
        } else {
            let data = pyro_dom::svg_geometry::serialize_path_data(&valid);
            page.dom.borrow_mut().set_attribute(n.id, "d", &data).js()?;
        }
        Ok(s.undefined())
    });
    def.method("getPathSegmentAtLength", 1, |s, n, args| {
        args.require(1, "SVGPathElement.getPathSegmentAtLength")?;
        // `float distance`: a non-finite value is a TypeError.
        let distance = args.get(0).to_number()? as f32;
        if !distance.is_finite() {
            return Err(JsError::Type("Failed to execute 'getPathSegmentAtLength' on 'SVGPathElement': The provided float value is non-finite.".into()));
        }
        let segments = svg_path_attribute_data(n);
        match pyro_dom::svg_geometry::path_segment_index_at_length(&segments, f64::from(distance)) {
            Some(index) => svg_path_segment_object(s, &segments[index]),
            None => Ok(s.null()),
        }
    });
});
fn svg_animated_points<C: JsClass<Data = NodeData>>(def: &mut ClassDef<C>) {
    def.getter("points", |s, n| collections::point_list(s, n, false));
    def.getter("animatedPoints", |s, n| collections::point_list(s, n, true));
}
simple_class!(SvgPolylineElement, "SVGPolylineElement", SvgGeometryElement, |def| { svg_animated_points(def); });
simple_class!(SvgPolygonElement, "SVGPolygonElement", SvgGeometryElement, |def| { svg_animated_points(def); });
simple_class!(SvgStopElement, "SVGStopElement", SvgElement, |def| {
    def.getter("offset", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &STOP_OFFSET)?.value()));
});
// The graphics elements that are boxes (SVG 2 `image`, `foreignObject`, `use`): their geometry as
// SVGAnimatedLengths. (The elements were plain SVGGraphicsElements.)
static LEN_411: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "textLength", initial: "0", dir: collections::SvgLengthDir::Other, slot: 411 };
static LEN_414: collections::SvgLengthAttr = collections::SvgLengthAttr { attr: "startOffset", initial: "0", dir: collections::SvgLengthDir::Other, slot: 414 };
simple_class!(SvgImageElement, "SVGImageElement", SvgGraphicsElement, |def| {
    svg_aspect_ratio(def);
    svg_href(def);
    reflect_cors!(def, "crossOrigin", "crossorigin");
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_enum!(def, "fetchPriority", "fetchpriority", FETCH_PRIORITY);
    // As HTMLImageElement's, for the request of its href (SVG 2 / HTML image decode).
    def.promise_method("decode", 0, |s, n, _a| crate::image_decode::decode(s, n.page(), n.id));
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_324)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_327)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_330)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_333)?.value()));
});
simple_class!(SvgForeignObjectElement, "SVGForeignObjectElement", SvgGraphicsElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_324)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_327)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_330)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_333)?.value()));
});
simple_class!(SvgUseElement, "SVGUseElement", SvgGraphicsElement, |def| {
    svg_href(def);
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_324)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_327)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_330)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_333)?.value()));
});
// SVG 2 text content elements: `textLength` (and `startOffset` of a `textPath`) as
// SVGAnimatedLengths. Not implemented yet: the text measuring methods and the
// `x`, `y`, `dx`, `dy` and `rotate` lists of the positioning elements.
static LENGTH_ADJUST: collections::SvgEnum = collections::SvgEnum { attr: "lengthAdjust", keywords: &["spacing", "spacingAndGlyphs"], initial: 1, slot: 423 };
static TEXT_METHOD: collections::SvgEnum = collections::SvgEnum { attr: "method", keywords: &["align", "stretch"], initial: 1, slot: 424 };
static TEXT_SPACING: collections::SvgEnum = collections::SvgEnum { attr: "spacing", keywords: &["auto", "exact"], initial: 2, slot: 425 };
static TEXT_SIDE: collections::SvgEnum = collections::SvgEnum { attr: "side", keywords: &["left", "right"], initial: 1, slot: 426 };
static MARKER_ORIENT: collections::SvgEnum = collections::SvgEnum { attr: "orient", keywords: &["auto", "0", "auto-start-reverse"], initial: 2, slot: 427 };

macro_rules! svg_enum {
    ($def:expr, $prop:literal, $e:expr) => {
        $def.getter($prop, |s, n| Ok(collections::animated_enumeration(s, n.page(), n.id, &$e)?.value()));
    };
}

simple_class!(SvgTextContentElement, "SVGTextContentElement", SvgGraphicsElement, |def| {
    def.getter("textLength", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_411)?.value()));
    svg_enum!(def, "lengthAdjust", LENGTH_ADJUST);
    def.constant("LENGTHADJUST_UNKNOWN", 0.0);
    def.constant("LENGTHADJUST_SPACING", 1.0);
    def.constant("LENGTHADJUST_SPACINGANDGLYPHS", 2.0);
    // The query methods answer from the layout of the whole `<text>` (`svg_text`): the element's
    // characters are its range of it.
    def.method("getNumberOfChars", 0, |s, n, _a| {
        let (_, range) = svg_text_range(n);
        Ok(s.number((range.1 - range.0) as f64))
    });
    def.method("getComputedTextLength", 0, |s, n, _a| {
        let (layout, range) = svg_text_range(n);
        Ok(s.number(layout.length(range.0, range.1)))
    });
    def.method("getSubStringLength", 2, |s, n, a| {
        a.require(2, "SVGTextContentElement.getSubStringLength")?;
        let (charnum, nchars) = (to_u32(a.get(0))? as usize, to_u32(a.get(1))? as usize);
        let (layout, range) = svg_text_range(n);
        let (from, to) = svg_text_substring(range, charnum, nchars)?;
        Ok(s.number(layout.length(from, to)))
    });
    def.method("getStartPositionOfChar", 1, |s, n, a| {
        a.require(1, "SVGTextContentElement.getStartPositionOfChar")?;
        let (layout, range) = svg_text_range(n);
        let i = svg_text_char(range, to_u32(a.get(0))? as usize)?;
        let (x, y) = layout.start(i);
        collections::detached_point(s, x, y)
    });
    def.method("getEndPositionOfChar", 1, |s, n, a| {
        a.require(1, "SVGTextContentElement.getEndPositionOfChar")?;
        let (layout, range) = svg_text_range(n);
        let i = svg_text_char(range, to_u32(a.get(0))? as usize)?;
        let (x, y) = layout.end(i);
        collections::detached_point(s, x, y)
    });
    def.method("getExtentOfChar", 1, |s, n, a| {
        a.require(1, "SVGTextContentElement.getExtentOfChar")?;
        let (layout, range) = svg_text_range(n);
        let i = svg_text_char(range, to_u32(a.get(0))? as usize)?;
        crate::canvas::svg_rect_value(s, n.page(), layout.extent(i))
    });
    def.method("getRotationOfChar", 1, |s, n, a| {
        a.require(1, "SVGTextContentElement.getRotationOfChar")?;
        let (layout, range) = svg_text_range(n);
        let i = svg_text_char(range, to_u32(a.get(0))? as usize)?;
        Ok(s.number(layout.chars[i].rotate))
    });
    // `optional DOMPointInit point = {}`: the character whose glyph cell holds it, -1 for none.
    def.method("getCharNumAtPosition", 0, |s, n, a| {
        let Some((x, y)) = dom_point_init(a.get(0))? else { return Ok(s.number(-1.0)) };
        let (layout, range) = svg_text_range(n);
        Ok(s.number(f64::from(layout.char_at(range.0, range.1, x, y))))
    });
    def.method("selectSubString", 2, |s, n, a| {
        a.require(2, "SVGTextContentElement.selectSubString")?;
        let (charnum, nchars) = (to_u32(a.get(0))? as usize, to_u32(a.get(1))? as usize);
        let (layout, range) = svg_text_range(n);
        let (from, to) = svg_text_substring(range, charnum, nchars)?;
        if from < to {
            let (first, last) = (&layout.chars[from], &layout.chars[to - 1]);
            let (anchor, focus) = ((first.node, first.offset), (last.node, last.offset + 1));
            crate::editing::set_selection(n.page(), anchor, focus);
        }
        Ok(s.undefined())
    });
});
/// The layout of the `<text>` the element is in, and the range of it the element holds.
fn svg_text_range(n: &NodeData) -> (std::rc::Rc<crate::svg_text::TextLayout>, (usize, usize)) {
    let page = n.page();
    let dom = page.dom.borrow();
    let layout = page.layout();
    let text = crate::svg_text::layout_of(page, &dom, &layout, n.id);
    let range = text.range(n.id);
    (text, range)
}
/// `[from, to)` of the layout's characters for `getSubStringLength(charnum, nchars)`: IndexSizeError
/// past the last character, `nchars` cut at the end.
fn svg_text_substring(range: (usize, usize), charnum: usize, nchars: usize) -> JsResult<(usize, usize)> {
    let count = range.1 - range.0;
    if charnum >= count {
        return Err(JsError::dom("IndexSizeError", "The character index provided is out of range."));
    }
    Ok((range.0 + charnum, range.0 + charnum + nchars.min(count - charnum)))
}
fn svg_text_char(range: (usize, usize), charnum: usize) -> JsResult<usize> {
    if charnum >= range.1 - range.0 {
        return Err(JsError::dom("IndexSizeError", "The character index provided is out of range."));
    }
    Ok(range.0 + charnum)
}
simple_class!(SvgTextPositioningElement, "SVGTextPositioningElement", SvgTextContentElement, |def| {
    def.getter("x", |s, n| collections::animated_length_list(s, n, "x"));
    def.getter("y", |s, n| collections::animated_length_list(s, n, "y"));
    def.getter("dx", |s, n| collections::animated_length_list(s, n, "dx"));
    def.getter("dy", |s, n| collections::animated_length_list(s, n, "dy"));
    def.getter("rotate", |s, n| collections::animated_number_list(s, n, "rotate"));
});
simple_class!(SvgTextElement, "SVGTextElement", SvgTextPositioningElement);
simple_class!(SvgTSpanElement, "SVGTSpanElement", SvgTextPositioningElement);
simple_class!(SvgTextPathElement, "SVGTextPathElement", SvgTextContentElement, |def| {
    svg_href(def);
    def.getter("startOffset", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_414)?.value()));
    svg_enum!(def, "method", TEXT_METHOD);
    svg_enum!(def, "spacing", TEXT_SPACING);
    svg_enum!(def, "side", TEXT_SIDE);
    def.constant("TEXTPATH_SIDETYPE_UNKNOWN", 0.0);
    def.constant("TEXTPATH_SIDETYPE_LEFT", 1.0);
    def.constant("TEXTPATH_SIDETYPE_RIGHT", 2.0);
    def.constant("TEXTPATH_METHODTYPE_UNKNOWN", 0.0);
    def.constant("TEXTPATH_METHODTYPE_ALIGN", 1.0);
    def.constant("TEXTPATH_METHODTYPE_STRETCH", 2.0);
    def.constant("TEXTPATH_SPACINGTYPE_UNKNOWN", 0.0);
    def.constant("TEXTPATH_SPACINGTYPE_AUTO", 1.0);
    def.constant("TEXTPATH_SPACINGTYPE_EXACT", 2.0);
});
simple_class!(SvgRectElement, "SVGRectElement", SvgGeometryElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_324)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_327)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_378)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_381)?.value()));
    def.getter("rx", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_384)?.value()));
    def.getter("ry", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_387)?.value()));
});
simple_class!(SvgCircleElement, "SVGCircleElement", SvgGeometryElement, |def| {
    def.getter("cx", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_390)?.value()));
    def.getter("cy", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_393)?.value()));
    def.getter("r", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_396)?.value()));
});
simple_class!(SvgEllipseElement, "SVGEllipseElement", SvgGeometryElement, |def| {
    def.getter("cx", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_390)?.value()));
    def.getter("cy", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_393)?.value()));
    def.getter("rx", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_384)?.value()));
    def.getter("ry", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_387)?.value()));
});
simple_class!(SvgLineElement, "SVGLineElement", SvgGeometryElement, |def| {
    def.getter("x1", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_399)?.value()));
    def.getter("y1", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_402)?.value()));
    def.getter("x2", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_405)?.value()));
    def.getter("y2", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_408)?.value()));
});

// SVG 2 elements with enumerated attributes, as `SVGAnimatedEnumeration`s
// (`collections::SvgEnum`: the keywords, in the order of their values from 1).
const UNITS: &[&str] = &["userSpaceOnUse", "objectBoundingBox"];
static CLIP_PATH_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "clipPathUnits", keywords: UNITS, initial: 1, slot: 22 };
static MASK_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "maskUnits", keywords: UNITS, initial: 2, slot: 23 };
static MASK_CONTENT_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "maskContentUnits", keywords: UNITS, initial: 1, slot: 24 };
static PATTERN_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "patternUnits", keywords: UNITS, initial: 2, slot: 25 };
static PATTERN_CONTENT_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "patternContentUnits", keywords: UNITS, initial: 1, slot: 26 };
static GRADIENT_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "gradientUnits", keywords: UNITS, initial: 2, slot: 27 };
static SPREAD_METHOD: collections::SvgEnum =
    collections::SvgEnum { attr: "spreadMethod", keywords: &["pad", "reflect", "repeat"], initial: 1, slot: 28 };
static FILTER_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "filterUnits", keywords: UNITS, initial: 2, slot: 29 };
static PRIMITIVE_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "primitiveUnits", keywords: UNITS, initial: 1, slot: 30 };
static MARKER_UNITS: collections::SvgEnum =
    collections::SvgEnum { attr: "markerUnits", keywords: &["userSpaceOnUse", "strokeWidth"], initial: 2, slot: 31 };

/// The `SVGUnitTypes` constants, which the elements with units attributes include.
fn unit_type_constants<C: JsClass>(def: &mut ClassDef<C>) {
    def.constant("SVG_UNIT_TYPE_UNKNOWN", 0.0);
    def.constant("SVG_UNIT_TYPE_USERSPACEONUSE", 1.0);
    def.constant("SVG_UNIT_TYPE_OBJECTBOUNDINGBOX", 2.0);
}

pub struct SvgUnitTypes;
impl JsClass for SvgUnitTypes {
    const NAME: &'static str = "SVGUnitTypes";
    type Data = ();
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        unit_type_constants(def);
    }
}

simple_class!(SvgClipPathElement, "SVGClipPathElement", SvgElement, |def| {
    svg_enum!(def, "clipPathUnits", CLIP_PATH_UNITS);
    def.getter("transform", |s, n| Ok(collections::animated_transform_list(s, n.page(), n.id, "transform")?.value()));
});
simple_class!(SvgMaskElement, "SVGMaskElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_312)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_315)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_318)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_321)?.value()));
    svg_enum!(def, "maskUnits", MASK_UNITS);
    svg_enum!(def, "maskContentUnits", MASK_CONTENT_UNITS);
});
simple_class!(SvgPatternElement, "SVGPatternElement", SvgElement, |def| {
    svg_fit_to_view_box(def);
    svg_href(def);
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_324)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_327)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_330)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_333)?.value()));
    svg_enum!(def, "patternUnits", PATTERN_UNITS);
    svg_enum!(def, "patternContentUnits", PATTERN_CONTENT_UNITS);
    def.getter("patternTransform", |s, n| Ok(collections::animated_transform_list(s, n.page(), n.id, "patternTransform")?.value()));
});
simple_class!(SvgGradientElement, "SVGGradientElement", SvgElement, |def| {
    svg_href(def);
    def.constant("SVG_SPREADMETHOD_UNKNOWN", 0.0);
    def.constant("SVG_SPREADMETHOD_PAD", 1.0);
    def.constant("SVG_SPREADMETHOD_REFLECT", 2.0);
    def.constant("SVG_SPREADMETHOD_REPEAT", 3.0);
    svg_enum!(def, "gradientUnits", GRADIENT_UNITS);
    def.getter("gradientTransform", |s, n| Ok(collections::animated_transform_list(s, n.page(), n.id, "gradientTransform")?.value()));
    svg_enum!(def, "spreadMethod", SPREAD_METHOD);
});
simple_class!(SvgLinearGradientElement, "SVGLinearGradientElement", SvgGradientElement, |def| {
    def.getter("x1", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_336)?.value()));
    def.getter("y1", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_339)?.value()));
    def.getter("x2", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_342)?.value()));
    def.getter("y2", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_345)?.value()));
});
simple_class!(SvgRadialGradientElement, "SVGRadialGradientElement", SvgGradientElement, |def| {
    def.getter("cx", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_348)?.value()));
    def.getter("cy", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_351)?.value()));
    def.getter("r", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_354)?.value()));
    def.getter("fx", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_357)?.value()));
    def.getter("fy", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_360)?.value()));
    def.getter("fr", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_363)?.value()));
});
simple_class!(SvgFilterElement, "SVGFilterElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_312)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_315)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_318)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_321)?.value()));
    svg_enum!(def, "filterUnits", FILTER_UNITS);
    svg_enum!(def, "primitiveUnits", PRIMITIVE_UNITS);
});
simple_class!(SvgMarkerElement, "SVGMarkerElement", SvgElement, |def| {
    svg_fit_to_view_box(def);
    def.getter("refX", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_366)?.value()));
    def.getter("refY", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_369)?.value()));
    def.getter("markerWidth", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_372)?.value()));
    def.getter("markerHeight", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_375)?.value()));
    def.constant("SVG_MARKERUNITS_UNKNOWN", 0.0);
    def.constant("SVG_MARKERUNITS_USERSPACEONUSE", 1.0);
    def.constant("SVG_MARKERUNITS_STROKEWIDTH", 2.0);
    def.constant("SVG_MARKER_ORIENT_UNKNOWN", 0.0);
    def.constant("SVG_MARKER_ORIENT_AUTO", 1.0);
    def.constant("SVG_MARKER_ORIENT_ANGLE", 2.0);
    def.constant("SVG_MARKER_ORIENT_AUTO_START_REVERSE", 3.0);
    svg_enum!(def, "markerUnits", MARKER_UNITS);
    svg_enum!(def, "orientType", MARKER_ORIENT);
    def.getter("orientAngle", |s, n| Ok(collections::animated_angle(s, n.page(), n.id)?.value()));
    def.method("setOrientToAuto", 0, |s, n, _a| {
        n.page().dom.borrow_mut().set_attribute_ns(n.id, None, "orient", "auto").js()?;
        Ok(s.undefined())
    });
    def.method("setOrientToAngle", 1, |s, n, a| {
        a.require(1, "SVGMarkerElement.setOrientToAngle")?;
        let angle = collections::angle_string(s, a.get(0))?;
        n.page().dom.borrow_mut().set_attribute_ns(n.id, None, "orient", &angle).js()?;
        Ok(s.undefined())
    });
    def.accessor(
        "orient",
        |s, n| Ok(s.string(n.page().dom.borrow().get_attribute_ns(n.id, None, "orient").js()?.unwrap_or(""))),
        |_s, n, v| {
            let value = dom_string(v)?;
            n.page().dom.borrow_mut().set_attribute_ns(n.id, None, "orient", &value).js()
        },
    );
});

// SVG filter primitives (Filter Effects 1): their attributes as SVGAnimatedEnumeration, -String,
// -Number, -Integer and -Boolean values (`collections`), following the specification's IDL.
// The number lists (`values`, `tableValues`, `kernelMatrix`) are not yet implemented.
static FE_BLEND_MODE: collections::SvgEnum =
    collections::SvgEnum { attr: "mode", keywords: &["normal", "multiply", "screen", "darken", "lighten", "overlay", "color-dodge", "color-burn", "hard-light", "soft-light", "difference", "exclusion", "hue", "saturation", "color", "luminosity"], initial: 1, slot: 40 };
static FE_COLOR_MATRIX_TYPE: collections::SvgEnum =
    collections::SvgEnum { attr: "type", keywords: &["matrix", "saturate", "hueRotate", "luminanceToAlpha"], initial: 1, slot: 41 };
static FE_TRANSFER_TYPE: collections::SvgEnum =
    collections::SvgEnum { attr: "type", keywords: &["identity", "table", "discrete", "linear", "gamma"], initial: 1, slot: 42 };
static FE_COMPOSITE_OPERATOR: collections::SvgEnum =
    collections::SvgEnum { attr: "operator", keywords: &["over", "in", "out", "atop", "xor", "arithmetic", "lighter"], initial: 1, slot: 43 };
static FE_CONVOLVE_EDGE_MODE: collections::SvgEnum =
    collections::SvgEnum { attr: "edgeMode", keywords: &["duplicate", "wrap", "none"], initial: 1, slot: 44 };
static FE_BLUR_EDGE_MODE: collections::SvgEnum =
    collections::SvgEnum { attr: "edgeMode", keywords: &["duplicate", "wrap", "none"], initial: 3, slot: 45 };
static FE_X_CHANNEL: collections::SvgEnum =
    collections::SvgEnum { attr: "xChannelSelector", keywords: &["R", "G", "B", "A"], initial: 4, slot: 46 };
static FE_Y_CHANNEL: collections::SvgEnum =
    collections::SvgEnum { attr: "yChannelSelector", keywords: &["R", "G", "B", "A"], initial: 4, slot: 47 };
static FE_MORPHOLOGY_OPERATOR: collections::SvgEnum =
    collections::SvgEnum { attr: "operator", keywords: &["erode", "dilate"], initial: 1, slot: 48 };
static FE_TURBULENCE_TYPE: collections::SvgEnum =
    collections::SvgEnum { attr: "type", keywords: &["fractalNoise", "turbulence"], initial: 2, slot: 49 };
static FE_STITCH_TILES: collections::SvgEnum =
    collections::SvgEnum { attr: "stitchTiles", keywords: &["stitch", "noStitch"], initial: 2, slot: 50 };
static FE_ATTR_100: collections::SvgAttr = collections::SvgAttr { attrs: &["in"], part: collections::SvgPart::Whole, initial: 0.0, slot: 100 };
static FE_ATTR_101: collections::SvgAttr = collections::SvgAttr { attrs: &["in2"], part: collections::SvgPart::Whole, initial: 0.0, slot: 101 };
static FE_ATTR_102: collections::SvgAttr = collections::SvgAttr { attrs: &["result"], part: collections::SvgPart::Whole, initial: 0.0, slot: 102 };
static FE_ATTR_103: collections::SvgAttr = collections::SvgAttr { attrs: &["slope"], part: collections::SvgPart::Whole, initial: 1.0, slot: 103 };
static FE_ATTR_104: collections::SvgAttr = collections::SvgAttr { attrs: &["intercept"], part: collections::SvgPart::Whole, initial: 0.0, slot: 104 };
static FE_ATTR_105: collections::SvgAttr = collections::SvgAttr { attrs: &["amplitude"], part: collections::SvgPart::Whole, initial: 1.0, slot: 105 };
static FE_ATTR_106: collections::SvgAttr = collections::SvgAttr { attrs: &["exponent"], part: collections::SvgPart::Whole, initial: 1.0, slot: 106 };
static FE_ATTR_107: collections::SvgAttr = collections::SvgAttr { attrs: &["offset"], part: collections::SvgPart::Whole, initial: 0.0, slot: 107 };
static FE_ATTR_108: collections::SvgAttr = collections::SvgAttr { attrs: &["k1"], part: collections::SvgPart::Whole, initial: 0.0, slot: 108 };
static FE_ATTR_109: collections::SvgAttr = collections::SvgAttr { attrs: &["k2"], part: collections::SvgPart::Whole, initial: 0.0, slot: 109 };
static FE_ATTR_110: collections::SvgAttr = collections::SvgAttr { attrs: &["k3"], part: collections::SvgPart::Whole, initial: 0.0, slot: 110 };
static FE_ATTR_111: collections::SvgAttr = collections::SvgAttr { attrs: &["k4"], part: collections::SvgPart::Whole, initial: 0.0, slot: 111 };
static FE_ATTR_112: collections::SvgAttr = collections::SvgAttr { attrs: &["order"], part: collections::SvgPart::First, initial: 3.0, slot: 112 };
static FE_ATTR_113: collections::SvgAttr = collections::SvgAttr { attrs: &["order"], part: collections::SvgPart::Second, initial: 3.0, slot: 113 };
static FE_ATTR_114: collections::SvgAttr = collections::SvgAttr { attrs: &["divisor"], part: collections::SvgPart::Whole, initial: 1.0, slot: 114 };
static FE_ATTR_115: collections::SvgAttr = collections::SvgAttr { attrs: &["bias"], part: collections::SvgPart::Whole, initial: 0.0, slot: 115 };
static FE_ATTR_116: collections::SvgAttr = collections::SvgAttr { attrs: &["targetX"], part: collections::SvgPart::Whole, initial: 0.0, slot: 116 };
static FE_ATTR_117: collections::SvgAttr = collections::SvgAttr { attrs: &["targetY"], part: collections::SvgPart::Whole, initial: 0.0, slot: 117 };
static FE_ATTR_118: collections::SvgAttr = collections::SvgAttr { attrs: &["kernelUnitLength"], part: collections::SvgPart::First, initial: 0.0, slot: 118 };
static FE_ATTR_119: collections::SvgAttr = collections::SvgAttr { attrs: &["kernelUnitLength"], part: collections::SvgPart::Second, initial: 0.0, slot: 119 };
static FE_ATTR_120: collections::SvgAttr = collections::SvgAttr { attrs: &["preserveAlpha"], part: collections::SvgPart::Whole, initial: 0.0, slot: 120 };
static FE_ATTR_121: collections::SvgAttr = collections::SvgAttr { attrs: &["surfaceScale"], part: collections::SvgPart::Whole, initial: 1.0, slot: 121 };
static FE_ATTR_122: collections::SvgAttr = collections::SvgAttr { attrs: &["diffuseConstant"], part: collections::SvgPart::Whole, initial: 1.0, slot: 122 };
static FE_ATTR_123: collections::SvgAttr = collections::SvgAttr { attrs: &["azimuth"], part: collections::SvgPart::Whole, initial: 0.0, slot: 123 };
static FE_ATTR_124: collections::SvgAttr = collections::SvgAttr { attrs: &["elevation"], part: collections::SvgPart::Whole, initial: 0.0, slot: 124 };
static FE_ATTR_125: collections::SvgAttr = collections::SvgAttr { attrs: &["x"], part: collections::SvgPart::Whole, initial: 0.0, slot: 125 };
static FE_ATTR_126: collections::SvgAttr = collections::SvgAttr { attrs: &["y"], part: collections::SvgPart::Whole, initial: 0.0, slot: 126 };
static FE_ATTR_127: collections::SvgAttr = collections::SvgAttr { attrs: &["z"], part: collections::SvgPart::Whole, initial: 0.0, slot: 127 };
static FE_ATTR_128: collections::SvgAttr = collections::SvgAttr { attrs: &["pointsAtX"], part: collections::SvgPart::Whole, initial: 0.0, slot: 128 };
static FE_ATTR_129: collections::SvgAttr = collections::SvgAttr { attrs: &["pointsAtY"], part: collections::SvgPart::Whole, initial: 0.0, slot: 129 };
static FE_ATTR_130: collections::SvgAttr = collections::SvgAttr { attrs: &["pointsAtZ"], part: collections::SvgPart::Whole, initial: 0.0, slot: 130 };
static FE_ATTR_131: collections::SvgAttr = collections::SvgAttr { attrs: &["specularExponent"], part: collections::SvgPart::Whole, initial: 1.0, slot: 131 };
static FE_ATTR_132: collections::SvgAttr = collections::SvgAttr { attrs: &["limitingConeAngle"], part: collections::SvgPart::Whole, initial: 0.0, slot: 132 };
static FE_ATTR_133: collections::SvgAttr = collections::SvgAttr { attrs: &["scale"], part: collections::SvgPart::Whole, initial: 0.0, slot: 133 };
static FE_ATTR_134: collections::SvgAttr = collections::SvgAttr { attrs: &["dx"], part: collections::SvgPart::Whole, initial: 2.0, slot: 134 };
static FE_ATTR_135: collections::SvgAttr = collections::SvgAttr { attrs: &["dy"], part: collections::SvgPart::Whole, initial: 2.0, slot: 135 };
static FE_ATTR_136: collections::SvgAttr = collections::SvgAttr { attrs: &["stdDeviation"], part: collections::SvgPart::First, initial: 2.0, slot: 136 };
static FE_ATTR_137: collections::SvgAttr = collections::SvgAttr { attrs: &["stdDeviation"], part: collections::SvgPart::Second, initial: 2.0, slot: 137 };
static FE_ATTR_138: collections::SvgAttr = collections::SvgAttr { attrs: &["stdDeviation"], part: collections::SvgPart::First, initial: 0.0, slot: 138 };
static FE_ATTR_139: collections::SvgAttr = collections::SvgAttr { attrs: &["stdDeviation"], part: collections::SvgPart::Second, initial: 0.0, slot: 139 };
static FE_ATTR_140: collections::SvgAttr = collections::SvgAttr { attrs: &["crossorigin"], part: collections::SvgPart::Whole, initial: 0.0, slot: 140 };
static SVG_HREF: collections::SvgAttr = collections::SvgAttr { attrs: &["href", "xlink:href"], part: collections::SvgPart::Whole, initial: 0.0, slot: 141 };
static FE_ATTR_142: collections::SvgAttr = collections::SvgAttr { attrs: &["radius"], part: collections::SvgPart::First, initial: 0.0, slot: 142 };
static FE_ATTR_143: collections::SvgAttr = collections::SvgAttr { attrs: &["radius"], part: collections::SvgPart::Second, initial: 0.0, slot: 143 };
static FE_ATTR_144: collections::SvgAttr = collections::SvgAttr { attrs: &["dx"], part: collections::SvgPart::Whole, initial: 0.0, slot: 144 };
static FE_ATTR_145: collections::SvgAttr = collections::SvgAttr { attrs: &["dy"], part: collections::SvgPart::Whole, initial: 0.0, slot: 145 };
static FE_ATTR_146: collections::SvgAttr = collections::SvgAttr { attrs: &["specularConstant"], part: collections::SvgPart::Whole, initial: 1.0, slot: 146 };
static FE_ATTR_147: collections::SvgAttr = collections::SvgAttr { attrs: &["baseFrequency"], part: collections::SvgPart::First, initial: 0.0, slot: 147 };
static FE_ATTR_148: collections::SvgAttr = collections::SvgAttr { attrs: &["baseFrequency"], part: collections::SvgPart::Second, initial: 0.0, slot: 148 };
static FE_ATTR_149: collections::SvgAttr = collections::SvgAttr { attrs: &["numOctaves"], part: collections::SvgPart::Whole, initial: 1.0, slot: 149 };
static FE_ATTR_150: collections::SvgAttr = collections::SvgAttr { attrs: &["seed"], part: collections::SvgPart::Whole, initial: 0.0, slot: 150 };
simple_class!(SvgFeBlendElement, "SVGFEBlendElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_FEBLEND_MODE_UNKNOWN", 0.0);
    def.constant("SVG_FEBLEND_MODE_NORMAL", 1.0);
    def.constant("SVG_FEBLEND_MODE_MULTIPLY", 2.0);
    def.constant("SVG_FEBLEND_MODE_SCREEN", 3.0);
    def.constant("SVG_FEBLEND_MODE_DARKEN", 4.0);
    def.constant("SVG_FEBLEND_MODE_LIGHTEN", 5.0);
    def.constant("SVG_FEBLEND_MODE_OVERLAY", 6.0);
    def.constant("SVG_FEBLEND_MODE_COLOR_DODGE", 7.0);
    def.constant("SVG_FEBLEND_MODE_COLOR_BURN", 8.0);
    def.constant("SVG_FEBLEND_MODE_HARD_LIGHT", 9.0);
    def.constant("SVG_FEBLEND_MODE_SOFT_LIGHT", 10.0);
    def.constant("SVG_FEBLEND_MODE_DIFFERENCE", 11.0);
    def.constant("SVG_FEBLEND_MODE_EXCLUSION", 12.0);
    def.constant("SVG_FEBLEND_MODE_HUE", 13.0);
    def.constant("SVG_FEBLEND_MODE_SATURATION", 14.0);
    def.constant("SVG_FEBLEND_MODE_COLOR", 15.0);
    def.constant("SVG_FEBLEND_MODE_LUMINOSITY", 16.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("in2", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_101)?.value()));
    svg_enum!(def, "mode", FE_BLEND_MODE);
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeColorMatrixElement, "SVGFEColorMatrixElement", SvgElement, |def| {
    def.getter("values", |s, n| collections::animated_number_list(s, n, "values"));
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_FECOLORMATRIX_TYPE_UNKNOWN", 0.0);
    def.constant("SVG_FECOLORMATRIX_TYPE_MATRIX", 1.0);
    def.constant("SVG_FECOLORMATRIX_TYPE_SATURATE", 2.0);
    def.constant("SVG_FECOLORMATRIX_TYPE_HUEROTATE", 3.0);
    def.constant("SVG_FECOLORMATRIX_TYPE_LUMINANCETOALPHA", 4.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    svg_enum!(def, "type", FE_COLOR_MATRIX_TYPE);
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeComponentTransferElement, "SVGFEComponentTransferElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgComponentTransferFunctionElement, "SVGComponentTransferFunctionElement", SvgElement, |def| {
    def.getter("tableValues", |s, n| collections::animated_number_list(s, n, "tableValues"));
    def.constant("SVG_FECOMPONENTTRANSFER_TYPE_UNKNOWN", 0.0);
    def.constant("SVG_FECOMPONENTTRANSFER_TYPE_IDENTITY", 1.0);
    def.constant("SVG_FECOMPONENTTRANSFER_TYPE_TABLE", 2.0);
    def.constant("SVG_FECOMPONENTTRANSFER_TYPE_DISCRETE", 3.0);
    def.constant("SVG_FECOMPONENTTRANSFER_TYPE_LINEAR", 4.0);
    def.constant("SVG_FECOMPONENTTRANSFER_TYPE_GAMMA", 5.0);
    svg_enum!(def, "type", FE_TRANSFER_TYPE);
    def.getter("slope", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_103)?.value()));
    def.getter("intercept", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_104)?.value()));
    def.getter("amplitude", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_105)?.value()));
    def.getter("exponent", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_106)?.value()));
    def.getter("offset", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_107)?.value()));
});
simple_class!(SvgFeFuncRElement, "SVGFEFuncRElement", SvgComponentTransferFunctionElement);
simple_class!(SvgFeFuncGElement, "SVGFEFuncGElement", SvgComponentTransferFunctionElement);
simple_class!(SvgFeFuncBElement, "SVGFEFuncBElement", SvgComponentTransferFunctionElement);
simple_class!(SvgFeFuncAElement, "SVGFEFuncAElement", SvgComponentTransferFunctionElement);
simple_class!(SvgFeCompositeElement, "SVGFECompositeElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_FECOMPOSITE_OPERATOR_UNKNOWN", 0.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_OVER", 1.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_IN", 2.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_OUT", 3.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_ATOP", 4.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_XOR", 5.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_ARITHMETIC", 6.0);
    def.constant("SVG_FECOMPOSITE_OPERATOR_LIGHTER", 7.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("in2", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_101)?.value()));
    svg_enum!(def, "operator", FE_COMPOSITE_OPERATOR);
    def.getter("k1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_108)?.value()));
    def.getter("k2", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_109)?.value()));
    def.getter("k3", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_110)?.value()));
    def.getter("k4", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_111)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeConvolveMatrixElement, "SVGFEConvolveMatrixElement", SvgElement, |def| {
    def.getter("kernelMatrix", |s, n| collections::animated_number_list(s, n, "kernelMatrix"));
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_EDGEMODE_UNKNOWN", 0.0);
    def.constant("SVG_EDGEMODE_DUPLICATE", 1.0);
    def.constant("SVG_EDGEMODE_WRAP", 2.0);
    def.constant("SVG_EDGEMODE_NONE", 3.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("orderX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedInteger>(s, n.page(), n.id, &FE_ATTR_112)?.value()));
    def.getter("orderY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedInteger>(s, n.page(), n.id, &FE_ATTR_113)?.value()));
    def.getter("divisor", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_114)?.value()));
    def.getter("bias", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_115)?.value()));
    def.getter("targetX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedInteger>(s, n.page(), n.id, &FE_ATTR_116)?.value()));
    def.getter("targetY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedInteger>(s, n.page(), n.id, &FE_ATTR_117)?.value()));
    svg_enum!(def, "edgeMode", FE_CONVOLVE_EDGE_MODE);
    def.getter("kernelUnitLengthX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_118)?.value()));
    def.getter("kernelUnitLengthY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_119)?.value()));
    def.getter("preserveAlpha", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedBoolean>(s, n.page(), n.id, &FE_ATTR_120)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeDiffuseLightingElement, "SVGFEDiffuseLightingElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("surfaceScale", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_121)?.value()));
    def.getter("diffuseConstant", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_122)?.value()));
    def.getter("kernelUnitLengthX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_118)?.value()));
    def.getter("kernelUnitLengthY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_119)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeDistantLightElement, "SVGFEDistantLightElement", SvgElement, |def| {
    def.getter("azimuth", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_123)?.value()));
    def.getter("elevation", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_124)?.value()));
});
simple_class!(SvgFePointLightElement, "SVGFEPointLightElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_125)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_126)?.value()));
    def.getter("z", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_127)?.value()));
});
simple_class!(SvgFeSpotLightElement, "SVGFESpotLightElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_125)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_126)?.value()));
    def.getter("z", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_127)?.value()));
    def.getter("pointsAtX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_128)?.value()));
    def.getter("pointsAtY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_129)?.value()));
    def.getter("pointsAtZ", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_130)?.value()));
    def.getter("specularExponent", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_131)?.value()));
    def.getter("limitingConeAngle", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_132)?.value()));
});
simple_class!(SvgFeDisplacementMapElement, "SVGFEDisplacementMapElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_CHANNEL_UNKNOWN", 0.0);
    def.constant("SVG_CHANNEL_R", 1.0);
    def.constant("SVG_CHANNEL_G", 2.0);
    def.constant("SVG_CHANNEL_B", 3.0);
    def.constant("SVG_CHANNEL_A", 4.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("in2", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_101)?.value()));
    def.getter("scale", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_133)?.value()));
    svg_enum!(def, "xChannelSelector", FE_X_CHANNEL);
    svg_enum!(def, "yChannelSelector", FE_Y_CHANNEL);
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeDropShadowElement, "SVGFEDropShadowElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("dx", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_134)?.value()));
    def.getter("dy", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_135)?.value()));
    def.getter("stdDeviationX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_136)?.value()));
    def.getter("stdDeviationY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_137)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
    def.method("setStdDeviation", 2, |s, n, a| {
        a.require(2, "setStdDeviation")?;
        let (x, y) = (a.get(0).to_number()? as f32, a.get(1).to_number()? as f32);
        if !x.is_finite() || !y.is_finite() {
            return Err(JsError::Type("Failed to execute 'setStdDeviation': The provided float value is non-finite.".into()));
        }
        n.page().dom.borrow_mut().set_attribute(n.id, "stdDeviation", &format!("{x} {y}")).js()?;
        Ok(s.undefined())
    });
});
simple_class!(SvgFeFloodElement, "SVGFEFloodElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeGaussianBlurElement, "SVGFEGaussianBlurElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_EDGEMODE_UNKNOWN", 0.0);
    def.constant("SVG_EDGEMODE_DUPLICATE", 1.0);
    def.constant("SVG_EDGEMODE_WRAP", 2.0);
    def.constant("SVG_EDGEMODE_NONE", 3.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("stdDeviationX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_138)?.value()));
    def.getter("stdDeviationY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_139)?.value()));
    svg_enum!(def, "edgeMode", FE_BLUR_EDGE_MODE);
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
    def.method("setStdDeviation", 2, |s, n, a| {
        a.require(2, "setStdDeviation")?;
        let (x, y) = (a.get(0).to_number()? as f32, a.get(1).to_number()? as f32);
        if !x.is_finite() || !y.is_finite() {
            return Err(JsError::Type("Failed to execute 'setStdDeviation': The provided float value is non-finite.".into()));
        }
        n.page().dom.borrow_mut().set_attribute(n.id, "stdDeviation", &format!("{x} {y}")).js()?;
        Ok(s.undefined())
    });
});
simple_class!(SvgFeImageElement, "SVGFEImageElement", SvgElement, |def| {
    svg_aspect_ratio(def);
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("crossOrigin", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_140)?.value()));
    svg_href(def);
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeMergeElement, "SVGFEMergeElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeMergeNodeElement, "SVGFEMergeNodeElement", SvgElement, |def| {
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
});
simple_class!(SvgFeMorphologyElement, "SVGFEMorphologyElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_MORPHOLOGY_OPERATOR_UNKNOWN", 0.0);
    def.constant("SVG_MORPHOLOGY_OPERATOR_ERODE", 1.0);
    def.constant("SVG_MORPHOLOGY_OPERATOR_DILATE", 2.0);
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    svg_enum!(def, "operator", FE_MORPHOLOGY_OPERATOR);
    def.getter("radiusX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_142)?.value()));
    def.getter("radiusY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_143)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeOffsetElement, "SVGFEOffsetElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("dx", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_144)?.value()));
    def.getter("dy", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_145)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeSpecularLightingElement, "SVGFESpecularLightingElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("surfaceScale", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_121)?.value()));
    def.getter("specularConstant", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_146)?.value()));
    def.getter("specularExponent", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_131)?.value()));
    def.getter("kernelUnitLengthX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_118)?.value()));
    def.getter("kernelUnitLengthY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_119)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeTileElement, "SVGFETileElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.getter("in1", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_100)?.value()));
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});
simple_class!(SvgFeTurbulenceElement, "SVGFETurbulenceElement", SvgElement, |def| {
    def.getter("x", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_300)?.value()));
    def.getter("y", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_303)?.value()));
    def.getter("width", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_306)?.value()));
    def.getter("height", |s, n| Ok(collections::animated_length(s, n.page(), n.id, &LEN_309)?.value()));
    def.constant("SVG_TURBULENCE_TYPE_UNKNOWN", 0.0);
    def.constant("SVG_TURBULENCE_TYPE_FRACTALNOISE", 1.0);
    def.constant("SVG_TURBULENCE_TYPE_TURBULENCE", 2.0);
    def.constant("SVG_STITCHTYPE_UNKNOWN", 0.0);
    def.constant("SVG_STITCHTYPE_STITCH", 1.0);
    def.constant("SVG_STITCHTYPE_NOSTITCH", 2.0);
    def.getter("baseFrequencyX", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_147)?.value()));
    def.getter("baseFrequencyY", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_148)?.value()));
    def.getter("numOctaves", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedInteger>(s, n.page(), n.id, &FE_ATTR_149)?.value()));
    def.getter("seed", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedNumber>(s, n.page(), n.id, &FE_ATTR_150)?.value()));
    svg_enum!(def, "stitchTiles", FE_STITCH_TILES);
    svg_enum!(def, "type", FE_TURBULENCE_TYPE);
    def.getter("result", |s, n| Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &FE_ATTR_102)?.value()));
});

// SVG 2 `a`: the link attributes it shares with HTML's.
simple_class!(SvgAElement, "SVGAElement", SvgGraphicsElement, |def| {
    define_interest_invoker(def);
    svg_href(def);
    def.getter("target", |s, n| {
        Ok(collections::animated_attr::<collections::SvgAnimatedString>(s, n.page(), n.id, &LINK_TARGET)?.value())
    });
    reflect_str!(def, "rel", "rel");
    reflect_tokens!(def, "relList", "rel");
    reflect_str!(def, "download", "download");
    reflect_usv!(def, "ping", "ping");
    reflect_enum!(def, "referrerPolicy", "referrerpolicy", REFERRER_POLICY);
    reflect_str!(def, "hreflang", "hreflang");
    reflect_str!(def, "type", "type");
    define_hyperlink_url_parts::<Self, true>(def);
});

// ----- document helpers ---------------------------------------------------------------

pub(crate) fn shadow_mode(dom: &Dom, root: NodeId) -> &'static str {
    match dom.shadow_root_mode(root) {
        Ok(Some(pyro_dom::ShadowRootMode::Closed)) => "closed",
        _ => "open",
    }
}

pub(crate) fn ready_state(page: &PageDom, doc: NodeId) -> &'static str {
    page.ready_state(doc)
}

fn cookie_url_for(page: &PageDom, doc: NodeId, realm_origin: Option<&str>) -> Option<pyro_net::Url> {
    let (raw, fallback) = {
        let dom = page.dom.borrow();
        let raw = dom.document_data(doc).map(|d| d.url.to_string()).unwrap_or_default();
        let fallback = dom.document_fallback_base_url(doc).ok().map(str::to_owned);
        (raw, fallback)
    };
    if let Ok(url) = pyro_net::Url::parse(&raw) {
        if matches!(url.scheme(), "http" | "https") {
            return Some(url);
        }
    }
    if raw == "about:blank" || raw.is_empty() {
        if let Some(fb) = fallback {
            if let Ok(url) = pyro_net::Url::parse(&fb) {
                if matches!(url.scheme(), "http" | "https") {
                    return Some(url);
                }
            }
        }
        if let Some(origin) = realm_origin.filter(|o| o.starts_with("http://") || o.starts_with("https://")) {
            if let Ok(url) = pyro_net::Url::parse(&format!("{origin}/")) {
                return Some(url);
            }
        }
    }
    None
}

pub(crate) fn document_cookie_in(page: &PageDom, doc: NodeId, realm_origin: Option<&str>) -> String {
    if page.document() != doc || !page.is_fully_active() {
        return String::new();
    }
    let (Some(net), Some(url)) = (page.net.borrow().clone(), cookie_url_for(page, doc, realm_origin)) else {
        return String::new();
    };
    // A third party without storage access sees no unpartitioned cookies (`crate::storage_access`).
    if page.cookie_blocking().is_some_and(|b| b.blocks(&url)) {
        return String::new();
    }
    let jar = page.cookie_jar(&net);
    let mut jar = jar.lock().unwrap();
    jar.document_cookie_in(&url, pyro_net::cookies::now_secs(), page.cookie_partition_key().as_deref(), page.cookie_site_context())
}

pub(crate) fn set_document_cookie_in(page: &PageDom, doc: NodeId, realm_origin: Option<&str>, value: &str) {
    if page.document() != doc || !page.is_fully_active() {
        return;
    }
    let (Some(net), Some(url)) = (page.net.borrow().clone(), cookie_url_for(page, doc, realm_origin)) else {
        return;
    };
    if !matches!(url.scheme(), "http" | "https") || page.cookie_blocking().is_some_and(|b| b.blocks(&url)) {
        return;
    }
    let jar = page.cookie_jar(&net);
    let mut jar = jar.lock().unwrap();
    jar.set_from_header_in(&url, value, pyro_net::cookies::Access::Script, pyro_net::cookies::now_secs(), page.cookie_partition_key().as_deref(), page.cookie_site_context());
}

pub(crate) fn create_event<'s>(s: &Scope<'s>, page: &Rc<PageDom>, iface: &str) -> JsResult<Value<'s>> {
    let i = match iface.to_ascii_lowercase().as_str() {
        "event" | "events" | "htmlevents" | "svgevents" => EventInterface::Event,
        "customevent" => EventInterface::CustomEvent,
        "uievent" | "uievents" => EventInterface::UiEvent,
        "focusevent" => EventInterface::FocusEvent,
        "mouseevent" | "mouseevents" => EventInterface::MouseEvent,
        "dragevent" => EventInterface::DragEvent,
        "keyboardevent" => EventInterface::KeyboardEvent,
        "messageevent" => EventInterface::MessageEvent,
        "hashchangeevent" => EventInterface::HashChangeEvent,
        "beforeunloadevent" => EventInterface::BeforeUnloadEvent,
        "compositionevent" => EventInterface::CompositionEvent,
        "devicemotionevent" => EventInterface::DeviceMotionEvent,
        "deviceorientationevent" => EventInterface::DeviceOrientationEvent,
        "storageevent" => EventInterface::StorageEvent,
        "textevent" => EventInterface::TextEvent,
        "touchevent" if page.max_touch_points() > 0 => EventInterface::TouchEvent,
        _ => return Err(JsError::dom("NotSupportedError", format!("The provided event type ('{iface}') is invalid."))),
    };
    let core = EventCore::new(page, i, "", false, false, false);
    core.state.borrow_mut().initialized = false;
    Ok(crate::event::wrap_event(s, &core)?.value())
}

pub(crate) fn create_range<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    crate::range::new_range(s, n.page(), n.id)
}

pub(crate) fn element_from_point<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    crate::layout_api::element_from_point(s, n, a)
}

pub(crate) fn elements_from_point<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    crate::layout_api::elements_from_point(s, n, a)
}

pub(crate) fn upgrade_if_custom<'s>(s: &Scope<'s>, page: &Rc<PageDom>, doc: NodeId, el: NodeId) -> JsResult<Value<'s>> {
    crate::custom::create_element_value(s, page, doc, el)
}

// ----- document.open / write / close ----------------------------------------
//
// Dynamic markup insertion on a loaded document (what Playwright's
// page.setContent does): open() empties the document and starts a
// script-created parser, write() parses into it synchronously, running inline
// classic scripts in the main world as they are reached (their own writes are
// parsed at the insertion point), and close() ends it;
// the embedder then reports DOMContentLoaded/load.
//
// While the network parser loads the document, a script it reached has that
// parser on loan (`PageDom::lend_network_parser`), so its writes parse at the
// insertion point too. External and module scripts in written markup go to the
// embedder's loader; a parser-blocking one stops tokenizing (later writes only
// queue input) until it was fetched and ran. External and module scripts have
// no insertion point otherwise, so their writes are ignored. A write or open
// outside any script while the network parser runs, which aborts the load in a
// browser, is reported explicitly as unsupported.

fn html_document(page: &PageDom, doc: NodeId) -> JsResult<()> {
    let html = page.dom.borrow().document_data(doc).map(|d| d.kind == pyro_dom::DocumentKind::Html).js()?;
    if !html {
        return Err(JsError::dom("InvalidStateError", "Only HTML documents support dynamic markup insertion."));
    }
    Ok(())
}

/// A script the network parser reached is running and `doc` is that parser's.
fn writes_to_network_parser(page: &PageDom, doc: NodeId) -> bool {
    page.network_parser_lent.get() && doc == page.document()
}

/// A written parser-blocking script of `doc` is pending: input only queues.
fn writes_blocked(page: &PageDom, doc: NodeId) -> bool {
    doc == page.document() && page.written_pending.get().is_some()
}

/// `document.open()` (the two-argument form; three arguments open a window).
pub(crate) fn document_open<'s>(s: &Scope<'s>, n: &NodeData, this: Object<'s>, a: Args<'s>) -> JsResult<Value<'s>> {
    let page = n.page();
    if a.len() >= 3 {
        // HTML `document.open(url, name, features)`: the window open steps of the document's
        // window (not whatever a page script put at `window.open`); InvalidAccessError for a
        // document without one.
        if n.id != page.document() || !page.is_fully_active() {
            return Err(JsError::dom("InvalidAccessError", "The document has no window object."));
        }
        return crate::window::window_open(s, page, &a);
    }
    html_document(page, n.id)?;
    crate::custom::check_dynamic_markup(page, n.id)?;
    check_same_origin_for_open(s, page)?;
    let document = this.value();
    // From a script the active parser is running, or after an active parser was aborted: no-op.
    if n.id == page.document()
        && (page.is_parser_aborted()
            || (((page.script_parser_active.get() && page.script_parser_doc.get() == Some(n.id))
                || writes_to_network_parser(page, n.id))
                && page.script_nesting.get() > 0))
    {
        return Ok(document);
    }
    // HTML document open steps step 6: ignore opens during unload.
    if n.id == page.document() && page.ignore_opens_during_unload() {
        return Ok(document);
    }
    open_document(s, page, n.id)?;
    Ok(document)
}

/// HTML document open steps step 7: document's origin must be same-origin (not merely
/// same-origin-domain) with the entry document's origin; bail out before any side effects.
fn check_same_origin_for_open(s: &Scope<'_>, page: &Rc<PageDom>) -> JsResult<()> {
    let blocked = || {
        JsError::dom(
            "SecurityError",
            "Failed to execute 'open' on 'Document': Refused to open a cross-origin document.",
        )
    };
    if let Some(realm) = pyro_js::entry_realm() {
        if let Ok(scope) = realm.scope() {
            if let Ok(entry) = crate::target::page_of(&scope) {
                let p_origin = page.origin_key();
                let e_origin = entry.origin_key();
                if Rc::ptr_eq(&entry, page) {
                    // When JSC drains microtasks inside an outer frame's `EntryGuard`,
                    // `entry_realm()` still names that outer frame even though the bottom JS stack
                    // frame belongs to another document (e.g. a Promise reaction).
                    if let Ok(stack) = s.current_stack() {
                        if let Some(bottom_url) = crate::window::bottom_js_stack_url(&stack) {
                            if !bottom_url.is_empty()
                                && !bottom_url.starts_with("about:")
                                && !page.matches_script_url_base(bottom_url)
                            {
                                if let Some(b_origin) = crate::storage::url_tuple_origin(bottom_url) {
                                    if !p_origin.is_empty() && b_origin != p_origin {
                                        return Err(blocked());
                                    }
                                }
                            }
                        }
                    }
                } else if !p_origin.is_empty() && !e_origin.is_empty() && e_origin != p_origin {
                    return Err(blocked());
                }
            }
        }
    }
    Ok(())
}

fn open_document(s: &Scope<'_>, page: &Rc<PageDom>, doc: NodeId) -> JsResult<()> {
    check_same_origin_for_open(s, page)?;
    if let Some(mut old) = page.script_parser.borrow_mut().take() {
        old.end();
    }
    // "Stop loading": a navigation of the frame that was started and has not
    // begun (a planned form submission) is dropped.
    if doc == page.document() {
        page.note_navigation_started();
    }
    page.written_scripts.borrow_mut().clear();
    page.written_pending.set(None);
    // Erase all event listeners and handlers of the document's shadow-including descendants and window.
    let mut keys: Vec<TargetKey> = {
        let dom = page.dom.borrow();
        dom.shadow_including_nodes(doc).js()?.into_iter().filter_map(|id| dom.node_key(id)).collect()
    };
    // An inactive document has no associated Window, while an active-but-not-fully-active
    // document keeps its detached Window key (`window_keys_for`). Its creator's listeners belong
    // to the displayed document.
    if doc == page.document() {
        keys.extend(page.window_keys_for(doc));
    }
    {
        let mut dom = page.dom.borrow_mut();
        for key in keys {
            dom.erase_listeners(key);
        }
        dom.replace_all(doc, None).js()?;
        // HTML document open steps: the document is in no-quirks mode until
        // the written markup's doctype (or its absence) says otherwise.
        dom.set_quirks_mode(doc, pyro_dom::QuirksMode::NoQuirks).js()?;
    }
    if doc == page.document() {
        page.note_document_opened_for_iframe_load();
    }
    // HTML document open steps: a frame's document opened from another
    // document's script takes the entry document's URL, without its fragment
    // (the frame's history entry is replaced, `PageHooks::document_reopened`). Only a fully
    // active one: a removed frame's document keeps its URL (WPT opening-the-input-stream/url).
    if doc == page.document() && page.is_fully_active() {
        if let Some(url) = entry_document_url(page, doc) {
            page.dom.borrow_mut().set_document_url(doc, &url).js()?;
        }
    }
    page.set_ready_state(doc, "loading");
    let mut parser = pyro_dom::parse::DocumentParser::new(page.dom.clone(), doc, !page.scripting_disabled()).js()?;
    parser.enable_template_patches();
    *page.script_parser.borrow_mut() = Some(parser);
    page.script_parser_active.set(true);
    page.script_parser_doc.set(Some(doc));
    page.script_parser_close.set(false);
    // The frame's document only: one made with createHTMLDocument (or
    // DOMParser) is no frame's, which neither loads again nor stops being
    // the initial about:blank document.
    if let Some(hooks) = page.hooks().filter(|_| doc == page.document()) {
        hooks.document_reopened();
    }
    Ok(())
}

/// The URL (fragment removed) of the entry global object's document when it
/// is not `doc` of `page`.
fn entry_document_url(page: &Rc<PageDom>, doc: NodeId) -> Option<String> {
    let realm = pyro_js::entry_realm()?;
    let scope = realm.scope().ok()?;
    let entry = crate::target::page_of(&scope).ok()?;
    let entry_doc = entry.document();
    if Rc::ptr_eq(&entry, page) && entry_doc == doc {
        return None;
    }
    // HTML document open steps: the URL is the entry document's only for a document of the same
    // origin (the document's own origin does not change with it). `origin_key` is equal for two
    // documents exactly when their origins are the same, an opaque origin only to itself.
    if entry.origin_key() != page.origin_key() {
        return None;
    }
    let dom = entry.dom.borrow();
    let url = &dom.document_data(entry_doc).ok()?.url;
    Some(url.split('#').next().unwrap_or_default().to_owned())
}

/// `document.write`/`writeln`.
pub(crate) fn document_write<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>, ln: bool) -> JsResult<Value<'s>> {
    let page = n.page();
    // Trusted Types (document write steps 1-2): the arguments are converted and joined first,
    // so a plain string throws its TypeError before an XML document's InvalidStateError
    // (Document-write-exception-order.xhtml). All-TrustedHTML arguments are used as they are;
    // otherwise the joined string goes through the policies once ("Document write[ln]").
    let mut inputs = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        inputs.push(crate::trusted_types::HtmlInput::convert(s, a.get(i))?);
    }
    let all_trusted = inputs.iter().all(|input| matches!(input, crate::trusted_types::HtmlInput::Trusted(_)));
    let mut text = String::new();
    for input in inputs {
        match input {
            crate::trusted_types::HtmlInput::Trusted(html) | crate::trusted_types::HtmlInput::String(html) => text.push_str(&html),
        }
    }
    if !all_trusted {
        text = crate::trusted_types::HtmlInput::String(text).compliant(s, page, if ln { "Document writeln" } else { "Document write" })?;
    }
    html_document(page, n.id)?;
    crate::custom::check_dynamic_markup(page, n.id)?;
    if ln {
        text.push('\n');
    }
    if (!page.script_parser_active.get() || page.script_parser_doc.get() != Some(n.id)) && !writes_to_network_parser(page, n.id) {
        // No insertion point: ignored from an external or module script, else
        // an implicit open on a loaded document.
        if page.ignore_destructive_writes.get() > 0 || (n.id == page.document() && page.ignore_opens_during_unload()) {
            return Ok(s.undefined());
        }
        open_document(s, page, n.id)?;
    }
    let blocked = writes_blocked(page, n.id);
    // What the write makes the parser insert is script-made markup (a Delegate-CH `<meta>` among it is not trusted).
    let event_start = page.dom.borrow().resource_event_len();
    let was_writing = page.dom.borrow_mut().set_parsing_written(true);
    let Some(step) = with_parser(page, n.id, |p| {
        if blocked {
            p.push_input(&text);
            pyro_dom::parse::ParseStep::NeedInput
        } else {
            p.feed(&text)
        }
    }) else {
        page.dom.borrow_mut().set_parsing_written(was_writing);
        return Ok(s.undefined());
    };
    let result = drive_parser(page, n.id, step);
    page.dom.borrow_mut().set_parsing_written(was_writing);
    page.note_fragment_image_source_locations(s, event_start);
    // From a script the parser is running, its deferred close waits until the
    // outer write returns.
    if page.script_nesting.get() == 0 && !writes_blocked(page, n.id) && page.script_parser_close.take() {
        close_document(page, n.id);
    }
    result.map(|_| s.undefined())
}

/// `document.close()`.
pub(crate) fn document_close<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let page = n.page();
    html_document(page, n.id)?;
    crate::custom::check_dynamic_markup(page, n.id)?;
    if !page.script_parser_active.get() || page.script_parser_doc.get() != Some(n.id) {
        return Ok(s.undefined());
    }
    if (n.id == page.document() && page.script_nesting.get() > 0) || writes_blocked(page, n.id) {
        // From a script the parser is running, or with a written script still
        // to come: close once the outer write returns or the script ran.
        page.script_parser_close.set(true);
        return Ok(s.undefined());
    }
    close_document(page, n.id);
    Ok(s.undefined())
}

fn close_document(page: &Rc<PageDom>, doc: NodeId) {
    if let Some(step) = with_parser(page, doc, |p| p.resume()) {
        let _ = drive_parser(page, doc, step);
    }
    // A blocking script at the very end of the input: close once it ran.
    if writes_blocked(page, doc) {
        page.script_parser_close.set(true);
        return;
    }
    let Some(mut parser) = page.script_parser.borrow_mut().take() else { return };
    parser.end();
    page.script_parser_active.set(false);
    page.script_parser_doc.set(None);
    crate::lifecycle::set_ready_state(page, doc, "interactive");
    // The frame's document only, as for `document_reopened`.
    if !page.hooks().filter(|_| doc == page.document()).is_some_and(|h| h.document_closed()) {
        let p = page.clone();
        page.post_task(Box::new(move || {
            if p.is_disposed() || p.document() != doc {
                return;
            }
            crate::lifecycle::dom_content_loaded(&p, doc);
            crate::lifecycle::load(&p, doc);
        }));
    }
}

/// Runs `f` on the parser writes to `doc` go to. The parser is borrowed only
/// for the tokenizer call, never while a script runs, so scripts can write to it.
fn with_parser<R>(page: &PageDom, doc: NodeId, f: impl FnOnce(&mut pyro_dom::parse::DocumentParser) -> R) -> Option<R> {
    let slot = if writes_to_network_parser(page, doc) { &page.network_parser } else { &page.script_parser };
    let mut parser = slot.borrow_mut().take()?;
    let result = f(&mut parser);
    let mut slot = slot.borrow_mut();
    if slot.is_none() {
        *slot = Some(parser);
    }
    Some(result)
}

/// Runs the parser until it needs input or a written script blocks it,
/// executing the inline scripts it yields. The first script error is returned
/// after parsing continued past it.
fn drive_parser(page: &Rc<PageDom>, doc: NodeId, mut step: pyro_dom::parse::ParseStep) -> JsResult<()> {
    let mut first_error = None;
    while let pyro_dom::parse::ParseStep::Script(node) = step {
        if let Err(err) = run_parser_script(page, doc, node) {
            first_error.get_or_insert(err);
        }
        if writes_blocked(page, doc) {
            break;
        }
        match with_parser(page, doc, |p| p.resume()) {
            Some(next) => step = next,
            None => break,
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn run_parser_script(page: &Rc<PageDom>, doc: NodeId, node: NodeId) -> JsResult<()> {
    use pyro_dom::script::ScriptKind;
    if page.scripting_disabled() {
        return Ok(());
    }
    let info = {
        let mut dom = page.dom.borrow_mut();
        let Ok(info) = dom.script_info(node) else { return Ok(()) };
        if info.already_started {
            return Ok(());
        }
        // HTML "prepare the script element", as the loader's `prepare_script`: an element
        // without source text, a disconnected one and a data block return before "already
        // started" is set, and are no longer parser-inserted, so a later `src`, text or
        // insertion prepares them like a script-created element
        // (html/semantics/scripting-1/the-script-element/execution-timing/026.html).
        if (info.src.is_none() && info.inline_text.is_empty())
            || !dom.is_connected(node).unwrap_or(false)
            || info.kind == ScriptKind::Data
        {
            let _ = dom.clear_parser_inserted(node);
            // Prepare step 4: without an `async` attribute it is now force async.
            if !info.async_ {
                let _ = dom.set_script_force_async(node, true);
            }
            return Ok(());
        }
        info
    };
    // A document without a browsing context (createHTMLDocument, DOMParser) has scripting
    // disabled: its scripts are already started and never run, even moved into a document
    // that has one (html/semantics/scripting-1/the-script-element/execution-timing/120.html).
    if crate::custom::document_page(page, doc).is_none() {
        let _ = page.dom.borrow_mut().mark_script_started(node);
        return Ok(());
    }
    match info.kind {
        ScriptKind::Classic if !info.nomodule && info.src.is_none() => {}
        ScriptKind::Classic if !info.nomodule => {
            return queue_written_script(page, doc, node, !info.async_ && !info.defer, "external")
        }
        ScriptKind::Module => return queue_written_script(page, doc, node, false, "module"),
        ScriptKind::ImportMap => {
            let _ = page.dom.borrow_mut().mark_script_started(node);
            register_written_import_map(page, doc, &info);
            return Ok(());
        }
        // nomodule classic scripts do not run.
        _ => {
            let _ = page.dom.borrow_mut().mark_script_started(node);
            return Ok(());
        }
    }
    // Trusted Types "prepare the script text" (matching loader.rs): when a parser-inserted
    // script's child text was mutated by DOM APIs (e.g. during a split `document.write`),
    // it no longer matches [[ScriptText]] and must pass through the default Trusted Types policy.
    let mut info = info;
    if crate::trusted_types::script_source_unverified(page, node, &info.inline_text) {
        let Some(realm) = page.main_world_realm() else { return Ok(()) };
        let scope = realm.scope()?;
        let checked = std::mem::take(&mut info.inline_text);
        let Some(source) = crate::trusted_types::script_source(&scope, page, node, &checked) else {
            return Ok(());
        };
        let dom = page.dom.borrow();
        let Ok(fresh) = dom.script_info(node) else { return Ok(()) };
        if fresh.already_started || !dom.is_connected(node).unwrap_or(false) || fresh.inline_text != checked {
            return Ok(());
        }
        if (fresh.src.is_none() && fresh.inline_text.is_empty()) || fresh.kind == ScriptKind::Data {
            return Ok(());
        }
        info = fresh;
        info.inline_text = source;
    }
    let _ = page.dom.borrow_mut().mark_script_started(node);
    // CSP `script-src-elem` for an inline script (its nonce, a hash, 'unsafe-inline'): blocked,
    // it does not run (no event).
    let nonce = crate::csp::element_nonce(page, node);
    if !crate::csp::inline_allowed(page, crate::csp::InlineKind::Script, &nonce, &info.inline_text, Some(node)) {
        return Ok(());
    }
    let url = page.dom.borrow().document_data(doc).map(|d| d.url.clone()).unwrap_or_default();
    eval_parser_script(page, doc, node, &info.inline_text, &url)
}

/// An import map in written markup, registered when the parser reaches it (as
/// the loader's `add_import_map` does for network markup) against the document
/// base URL then, so the module scripts after it resolve through it.
fn register_written_import_map(page: &Rc<PageDom>, doc: NodeId, info: &pyro_dom::script::ScriptInfo) {
    let Some(realm) = page.main_world_realm() else { return };
    let Ok(scope) = realm.scope() else { return };
    // HTML "prepare the script element": an import map with a `src` is not fetched; an `error` event is
    // queued at the element.
    if info.src.is_some() {
        let node = info.node;
        if page.dom.borrow_mut().add_ref(node).is_err() {
            return;
        }
        let p = page.clone();
        page.post_task(Box::new(move || {
            if !p.is_disposed() {
                crate::input::fire_simple(&p, node, "error", false, false);
            }
            p.dom.borrow_mut().release(node);
        }));
        return;
    }
    // Trusted Types "prepare the script element": run default policy before inline CSP check.
    let inline_text = if crate::trusted_types::script_source_unverified(page, info.node, &info.inline_text) {
        let Some(source) = crate::trusted_types::script_source(&scope, page, info.node, &info.inline_text) else {
            return;
        };
        source
    } else {
        info.inline_text.clone()
    };
    // CSP3 "Should element's inline type behavior be blocked": an import map is an inline script to the policy.
    let nonce = crate::csp::element_nonce(page, info.node);
    if !crate::csp::inline_allowed(page, crate::csp::InlineKind::Script, &nonce, &inline_text, Some(info.node)) {
        return;
    }
    let base = page.dom.borrow().document_base_url(doc).map(str::to_owned).unwrap_or_default();
    let resolved = scope.resolved_modules();
    let filtered = preprocess_import_map(&inline_text, &base, &resolved);
    let raw_map = filtered.as_deref().unwrap_or(&inline_text);
    match scope.add_import_map(raw_map, &base) {
        Ok(warnings) => {
            crate::css_modules::record_import_map(page, raw_map, &base);
            warnings.iter().for_each(|w| scope.console_warn(&format!("Import map: {w}")));
        }
        Err(JsError::Unsupported(what)) => {
            crate::css_modules::record_import_map(page, raw_map, &base);
            scope.console_warn(&format!("Ignored <script type=\"importmap\">: {what}"));
        }
        Err(e) => scope.report_exception(&e),
    }
}

/// Preprocesses an import map JSON string before passing it to JSC:
/// 1. Drops rules that would override entries already in `resolved` (HTML "merge existing and new
///    import maps", covering modules resolved before the first import map).
/// 2. Strips empty `{}` scopes so JSC's scope sort cannot misorder nested scopes.
pub fn preprocess_import_map(source: &str, base: &str, resolved: &[(String, String)]) -> Option<String> {
    let mut root = match serde_json::from_str::<serde_json::Value>(source) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => return None,
    };
    let base_url = url::Url::parse(base).ok()?;
    let mut changed = false;

    let normalize = |spec: &str| -> String {
        if spec.starts_with('/') || spec.starts_with("./") || spec.starts_with("../") {
            base_url.join(spec).map(|u| u.to_string()).unwrap_or_else(|_| spec.to_owned())
        } else if let Ok(u) = url::Url::parse(spec) {
            u.to_string()
        } else {
            spec.to_owned()
        }
    };
    let matches_key = |norm: &str, res_spec: &str| -> bool {
        norm == res_spec || (norm.ends_with('/') && res_spec.starts_with(norm))
    };
    let matches_scope = |norm_scope: &str, res_base: &str| -> bool {
        norm_scope == res_base || (norm_scope.ends_with('/') && res_base.starts_with(norm_scope))
    };

    if !resolved.is_empty() {
        if let Some(serde_json::Value::Object(imports)) = root.get_mut("imports") {
            let before = imports.len();
            imports.retain(|k, _| {
                let norm = normalize(k);
                !resolved.iter().any(|(_, res_spec)| matches_key(&norm, res_spec))
            });
            if imports.len() != before {
                changed = true;
            }
        }
    }

    if let Some(serde_json::Value::Object(scopes)) = root.get_mut("scopes") {
        let before_scopes = scopes.len();
        scopes.retain(|scope_key, scope_val| {
            let Some(scope_map) = scope_val.as_object_mut() else {
                return true;
            };
            if !resolved.is_empty() {
                if let Ok(norm_scope) = base_url.join(scope_key).map(|u| u.to_string()) {
                    let before = scope_map.len();
                    scope_map.retain(|k, _| {
                        let norm = normalize(k);
                        !resolved
                            .iter()
                            .any(|(res_base, res_spec)| matches_scope(&norm_scope, res_base) && matches_key(&norm, res_spec))
                    });
                    if scope_map.len() != before {
                        changed = true;
                    }
                }
            }
            !scope_map.is_empty()
        });
        if scopes.len() != before_scopes {
            changed = true;
        }
    }

    if !changed {
        return None;
    }
    serde_json::to_string(&serde_json::Value::Object(root)).ok()
}

/// Hands a script in written markup to the loader, which marks it started. A
/// parser-blocking one stops tokenizing until it ran.
fn queue_written_script(page: &PageDom, doc: NodeId, node: NodeId, blocking: bool, what: &str) -> JsResult<()> {
    let accepted = doc == page.document()
        && (page.network_parser_lent.get() || page.hooks().is_some_and(|h| h.written_script_queued()));
    if !accepted {
        let _ = page.dom.borrow_mut().mark_script_started(node);
        return Err(JsError::dom(
            "NotSupportedError",
            format!("{what} scripts in document.write markup are not supported by pyro"),
        ));
    }
    page.written_scripts.borrow_mut().push(node);
    if blocking {
        page.written_pending.set(Some(node));
    }
    Ok(())
}

/// Evaluates a script of the parser at its insertion point.
fn eval_parser_script(page: &Rc<PageDom>, doc: NodeId, node: NodeId, text: &str, url: &str) -> JsResult<()> {
    let Some(realm) = page.main_world_realm() else { return Ok(()) };
    let scope = realm.scope()?;
    page.note_executed_script(url);
    let outer_script = page.current_script();
    page.set_executing_classic_script(node);
    page.script_nesting.set(page.script_nesting.get() + 1);
    with_parser(page, doc, |p| p.open_insertion_point());
    crate::trusted_types::sync_compile_strings(&scope, page);
    if let Err(e) = scope.eval(text, Some(url), 1) {
        scope.report_exception(&e);
    }
    with_parser(page, doc, |p| p.close_insertion_point());
    page.script_nesting.set(page.script_nesting.get() - 1);
    page.set_current_script(outer_script);
    Ok(())
}

/// The loader fetched the parser-blocking script `node` written to the
/// script-created parser: runs it, then parses on.
pub(crate) fn written_script_fetched(page: &Rc<PageDom>, node: NodeId, url: &str, source: Result<String, String>) {
    // A later document.open() dropped the parser this script belonged to.
    if page.is_disposed() || page.written_pending.get() != Some(node) {
        return;
    }
    page.written_pending.set(None);
    let doc = page.document();
    match source {
        Ok(text) => {
            let _ = eval_parser_script(page, doc, node, &text, url);
        }
        Err(error) => {
            if let Some(realm) = page.main_world_realm() {
                if let Ok(scope) = realm.scope() {
                    crate::lifecycle::report_diagnostic(
                        &scope,
                        &JsError::Type(format!("Failed to load script: {error}").into()),
                    );
                }
            }
        }
    }
    if !writes_blocked(page, doc) {
        if let Some(step) = with_parser(page, doc, |p| p.resume()) {
            let _ = drive_parser(page, doc, step);
        }
    }
    if !writes_blocked(page, doc) && page.script_parser_close.take() {
        close_document(page, doc);
    }
}

pub(crate) fn dom_implementation<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Object<'s>> {
    let key = IdentityKey(n.page().id() | (1 << 60), n.id.index() as u64);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o);
    }
    let hold = crate::collections::NodeHold::new(n.page(), n.id)?;
    s.wrap::<DomImplementation>(hold, Some(key))
}

pub struct DomImplementation;
impl JsClass for DomImplementation {
    const NAME: &'static str = "DOMImplementation";
    type Data = crate::collections::NodeHold;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.method("createHTMLDocument", 0, |s, h, a| {
            let title = if a.get(0).is_undefined() { None } else { Some(dom_string(a.get(0))?) };
            let mut dom = h.page.dom.borrow_mut();
            let doc = dom.create_document(pyro_dom::DocumentKind::Html, "about:blank");
            let policies = dom.trusted_types_policies(h.page.document()).to_vec();
            if !policies.is_empty() {
                let _ = dom.inherit_csp_policies(doc, &policies);
            }
            let dt = dom.create_doctype(doc, "html", "", "").js()?;
            dom.append_child(doc, dt).js()?;
            let html = dom.create_element(doc, "html").js()?;
            dom.append_child(doc, html).js()?;
            let head = dom.create_element(doc, "head").js()?;
            dom.append_child(html, head).js()?;
            if let Some(title) = title {
                let t = dom.create_element(doc, "title").js()?;
                let text = dom.create_text(doc, &title).js()?;
                dom.append_child(t, text).js()?;
                dom.append_child(head, t).js()?;
            }
            let body = dom.create_element(doc, "body").js()?;
            dom.append_child(html, body).js()?;
            drop(dom);
            Ok(wrap_node(s, &h.page, doc)?.value())
        });
        def.method("createDocument", 2, |s, h, a| {
            a.require(2, "DOMImplementation.createDocument")?;
            let ns = opt_dom_string(a.get(0))?;
            let q = null_to_empty(a.get(1))?;
            let doctype =
                if a.get(2).is_nullish() { None } else { Some(crate::node::node_arg(s, a.get(2), "createDocument")?) };
            let mut dom = h.page.dom.borrow_mut();
            let doc = dom.create_document(pyro_dom::DocumentKind::Xml, "about:blank");
            let policies = dom.trusted_types_policies(h.page.document()).to_vec();
            if !policies.is_empty() {
                let _ = dom.inherit_csp_policies(doc, &policies);
            }
            let element = if q.is_empty() { None } else { Some(dom.create_element_ns(doc, ns.as_deref(), &q).js()?) };
            if let Some(dt) = doctype {
                dom.append_child(doc, dt).js()?;
            }
            if let Some(el) = element {
                dom.append_child(doc, el).js()?;
            }
            let content_type = match ns.as_deref() {
                Some("http://www.w3.org/1999/xhtml") => "application/xhtml+xml",
                Some("http://www.w3.org/2000/svg") => "image/svg+xml",
                _ => "application/xml",
            };
            let _ = dom.set_document_kind(doc, pyro_dom::DocumentKind::Xml, content_type, "UTF-8");
            drop(dom);
            Ok(wrap_node(s, &h.page, doc)?.value())
        });
        def.method("createDocumentType", 3, |s, h, a| {
            a.require(3, "DOMImplementation.createDocumentType")?;
            let (name, public, system) = (dom_string(a.get(0))?, dom_string(a.get(1))?, dom_string(a.get(2))?);
            pyro_dom::dom::validate_doctype_name(&name).js()?;
            let mut dom = h.page.dom.borrow_mut();
            let dt = dom.create_doctype(h.id, &name, &public, &system).js()?;
            drop(dom);
            Ok(wrap_node(s, &h.page, dt)?.value())
        });
        def.pure_method("hasFeature", 0, |s, _h, _a| Ok(s.boolean(true)));
    }
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<HtmlElement>();
    engine.register::<HtmlUnknownElement>();
    engine.register::<HtmlHtmlElement>();
    engine.register::<HtmlHeadElement>();
    engine.register::<HtmlBodyElement>();
    engine.register::<HtmlTitleElement>();
    engine.register::<HtmlMetaElement>();
    engine.register::<HtmlLinkElement>();
    engine.register::<HtmlStyleElement>();
    engine.register::<HtmlScriptElement>();
    engine.register::<HtmlDivElement>();
    engine.register::<HtmlSpanElement>();
    engine.register::<HtmlParagraphElement>();
    engine.register::<HtmlHeadingElement>();
    engine.register::<HtmlAnchorElement>();
    engine.register::<HtmlAreaElement>();
    engine.register::<HtmlImageElement>();
    engine.register::<HtmlInputElement>();
    engine.register::<HtmlTextAreaElement>();
    engine.register::<HtmlSelectElement>();
    engine.register::<HtmlOptionElement>();
    engine.register::<HtmlOptGroupElement>();
    engine.register::<HtmlButtonElement>();
    engine.register::<HtmlFormElement>();
    engine.register::<HtmlLabelElement>();
    engine.register::<HtmlFieldSetElement>();
    engine.register::<HtmlLegendElement>();
    engine.register::<HtmlUListElement>();
    engine.register::<HtmlOListElement>();
    engine.register::<HtmlLiElement>();
    engine.register::<HtmlTableElement>();
    engine.register::<HtmlTableSectionElement>();
    engine.register::<HtmlTableRowElement>();
    engine.register::<HtmlTableCellElement>();
    engine.register::<HtmlTableCaptionElement>();
    engine.register::<HtmlTableColElement>();
    engine.register::<HtmlIFrameElement>();
    engine.register::<HtmlFencedFrameElement>();
    engine.register::<HtmlPersistentWidgetElement>();
    engine.register::<HtmlTemplateElement>();
    engine.register::<HtmlSlotElement>();
    engine.register::<HtmlSelectedContentElement>();
    engine.register::<HtmlCanvasElement>();
    engine.register::<HtmlMediaElement>();
    engine.register::<HtmlVideoElement>();
    engine.register::<HtmlAudioElement>();
    engine.register::<HtmlBrElement>();
    engine.register::<HtmlHrElement>();
    engine.register::<HtmlPreElement>();
    engine.register::<HtmlQuoteElement>();
    engine.register::<HtmlDListElement>();
    engine.register::<HtmlDialogElement>();
    engine.register::<HtmlDetailsElement>();
    engine.register::<HtmlProgressElement>();
    engine.register::<HtmlMeterElement>();
    engine.register::<HtmlOutputElement>();
    engine.register::<HtmlDataListElement>();
    engine.register::<HtmlPictureElement>();
    engine.register::<HtmlSourceElement>();
    engine.register::<HtmlTimeElement>();
    engine.register::<HtmlDataElement>();
    engine.register::<HtmlBaseElement>();
    engine.register::<HtmlObjectElement>();
    engine.register::<HtmlEmbedElement>();
    engine.register::<HtmlMapElement>();
    engine.register::<HtmlModElement>();
    engine.register::<HtmlMenuElement>();
    engine.register::<HtmlMenuBarElement>();
    engine.register::<HtmlMenuListElement>();
    engine.register::<HtmlSubMenuElement>();
    engine.register::<HtmlMenuItemElement>();
    engine.register::<HtmlMenuItemCheckboxElement>();
    engine.register::<HtmlMenuItemRadioElement>();
    engine.register::<HtmlMarqueeElement>();
    engine.register::<HtmlFrameSetElement>();
    engine.register::<HtmlFrameElement>();
    engine.register::<HtmlFontElement>();
    engine.register::<HtmlDirectoryElement>();
    engine.register::<HtmlParamElement>();
    engine.register::<HtmlTrackElement>();
    engine.register::<HtmlGeolocationElement>();
    engine.register::<HtmlInstallElement>();
    engine.register::<HtmlUserMediaElement>();
    engine.register::<HtmlCameraElement>();
    engine.register::<HtmlMicrophoneElement>();
    engine.register::<SvgElement>();
    engine.register::<MathMlElement>();
    engine.register::<MathMlAnchorElement>();
    engine.register::<SvgGraphicsElement>();
    engine.register::<SvgGElement>();
    engine.register::<SvgDefsElement>();
    engine.register::<SvgSwitchElement>();
    engine.register::<SvgDescElement>();
    engine.register::<SvgMetadataElement>();
    engine.register::<SvgTitleElement>();
    engine.register::<SvgMPathElement>();
    engine.register::<SvgSvgElement>();
    engine.register::<SvgSymbolElement>();
    engine.register::<SvgViewElement>();
    engine.register::<SvgAElement>();
    engine.register::<SvgClipPathElement>();
    engine.register::<SvgMaskElement>();
    engine.register::<SvgPatternElement>();
    engine.register::<SvgGradientElement>();
    engine.register::<SvgLinearGradientElement>();
    engine.register::<SvgRadialGradientElement>();
    engine.register::<SvgFilterElement>();
    engine.register::<SvgUnitTypes>();
    engine.register::<SvgMarkerElement>();
    engine.register::<SvgGeometryElement>();
    engine.register::<SvgImageElement>();
    engine.register::<SvgForeignObjectElement>();
    engine.register::<SvgUseElement>();
    engine.register::<SvgTextContentElement>();
    engine.register::<SvgTextPositioningElement>();
    engine.register::<SvgTextElement>();
    engine.register::<SvgTSpanElement>();
    engine.register::<SvgTextPathElement>();
    engine.register::<SvgStopElement>();
    engine.register::<SvgScriptElement>();
    engine.register::<SvgStyleElement>();
    engine.register::<SvgPathElement>();
    engine.register::<SvgPolylineElement>();
    engine.register::<SvgPolygonElement>();
    engine.register::<SvgRectElement>();
    engine.register::<SvgCircleElement>();
    engine.register::<SvgEllipseElement>();
    engine.register::<SvgLineElement>();
    engine.register::<SvgComponentTransferFunctionElement>();
    engine.register::<SvgFeBlendElement>();
    engine.register::<SvgFeColorMatrixElement>();
    engine.register::<SvgFeComponentTransferElement>();
    engine.register::<SvgFeFuncRElement>();
    engine.register::<SvgFeFuncGElement>();
    engine.register::<SvgFeFuncBElement>();
    engine.register::<SvgFeFuncAElement>();
    engine.register::<SvgFeCompositeElement>();
    engine.register::<SvgFeConvolveMatrixElement>();
    engine.register::<SvgFeDiffuseLightingElement>();
    engine.register::<SvgFeDistantLightElement>();
    engine.register::<SvgFePointLightElement>();
    engine.register::<SvgFeSpotLightElement>();
    engine.register::<SvgFeDisplacementMapElement>();
    engine.register::<SvgFeDropShadowElement>();
    engine.register::<SvgFeFloodElement>();
    engine.register::<SvgFeGaussianBlurElement>();
    engine.register::<SvgFeImageElement>();
    engine.register::<SvgFeMergeElement>();
    engine.register::<SvgFeMergeNodeElement>();
    engine.register::<SvgFeMorphologyElement>();
    engine.register::<SvgFeOffsetElement>();
    engine.register::<SvgFeSpecularLightingElement>();
    engine.register::<SvgFeTileElement>();
    engine.register::<SvgFeTurbulenceElement>();
    engine.register::<DomImplementation>();
}

// Option getters can call back into JS; convert before focus/DOM borrows.
fn focus_element<'s>(s: &Scope<'s>, n: &NodeData, a: Args<'s>) -> JsResult<Value<'s>> {
    let value = a.get(0);
    let (prevent_scroll, focus_visible) = if value.is_null() || value.is_undefined() {
        (false, None)
    } else {
        let options = value.as_object().ok_or_else(|| JsError::Type("Focus options must be an object".into()))?;
        let focus_visible = options.get_atom("focusVisible")?;
        (options.get_atom("preventScroll")?.to_bool(), (!focus_visible.is_undefined()).then(|| focus_visible.to_bool()))
    };
    // Chrome's `HTMLLabelElement::focus`: a label that is not a focusable area itself (no valid
    // `tabindex`, not rendered, or inert) passes focus to its labeled control (WPT
    // the-dialog-element/inert-label-focus: the control in a modal dialog takes it).
    let target = {
        let is_label = n.page().dom.borrow().element(n.id).is_ok_and(|e| e.is_html() && &*e.name.local == "label");
        if is_label {
            let layout = n.page().layout();
            let dom = n.page().dom.borrow();
            if crate::input::is_focusable_area(&layout, &dom, n.id) {
                n.id
            } else {
                dom.labeled_control(n.id).ok().flatten().unwrap_or(n.id)
            }
        } else {
            n.id
        }
    };
    crate::input::focus_element_from_script(n.page(), target, prevent_scroll, focus_visible);
    Ok(s.undefined())
}

#[cfg(test)]
mod tests {
    use super::{resolve_against, resolve_simple};

    /// `resolve_simple` answers only where the URL parser returns the same
    /// string, over bases and values around each of its conditions.
    #[test]
    fn simple_paths_resolve_as_the_parser_does() {
        let bases = [
            "http://127.0.0.1:5173/",
            "http://127.0.0.1:5173/app/page?q=1#f",
            "https://example.com/a/b/c",
            "https://user:pw@example.com:8443/x/",
            "http://EXAMPLE.com/",
            "http://example.com:80/",
            "file:///tmp/x.html",
            "data:text/html,x",
            "about:blank",
            "blob:http://example.com/uuid",
        ];
        let values = [
            "/assets/index-B8Zr9I8L.js",
            "/assets/__root-BOYMu7E6.js",
            "/",
            "/a//b",
            "//cdn.example.com/x.js",
            "/./x",
            "/a/../x",
            "/a/..",
            "/a/.",
            "/.hidden/..x/x..",
            "/a/b%20c",
            "/a b",
            "/a?b",
            "/a#b",
            "/a\\b",
            "/a\tb",
            "/é",
            "/a:b@c;d=e,f+g*h(i)j'k&l$m!n~o_p.q-r",
            "/a^b",
            "/a|b",
            "/a{b}",
            "/a`b",
            "/a\"b",
            "/a<b>",
            " /a",
            "/a ",
            "x.js",
            "./x.js",
            "../x.js",
            "",
            "http://127.0.0.1:5173/assets/x.js",
            "http://127.0.0.1:5173//x.js",
            "http://127.0.0.1:5173/./x.js",
            "http://127.0.0.1:51730/x.js",
            "http://127.0.0.1:5173",
            "http://127.0.0.1:5173?x",
            "https://example.com/a/b",
            "https://example.com:443/a",
            "https://user:pw@example.com:8443/y",
            "http://example.com/",
            "http://example.com:80/x",
            "HTTP://example.com/x",
        ];
        let mut answered = 0;
        for b in bases {
            let base = pyro_net::Url::parse(b).unwrap();
            for v in values {
                let parser = resolve_against(Some(&base), v, encoding_rs::UTF_8);
                if let Some(simple) = resolve_simple(&base, v) {
                    assert_eq!(simple, parser, "base {b:?}, value {v:?}");
                    answered += 1;
                }
            }
        }
        assert!(answered >= 20, "{answered} values answered without the parser");
        let base = pyro_net::Url::parse("http://127.0.0.1:5173/").unwrap();
        assert_eq!(resolve_simple(&base, "/assets/x.js").as_deref(), Some("http://127.0.0.1:5173/assets/x.js"));
        assert_eq!(
            resolve_simple(&base, "http://127.0.0.1:5173/assets/x.js").as_deref(),
            Some("http://127.0.0.1:5173/assets/x.js")
        );
    }
}

#[cfg(test)]
mod canvas_dimension_tests {
    use super::canvas_dimension;

    #[test]
    fn canvas_dimensions_follow_the_rules_for_non_negative_integers_and_the_reflected_range() {
        assert_eq!(canvas_dimension(Some("100px"), 300), 100);
        assert_eq!(canvas_dimension(Some(" 40"), 150), 40);
        assert_eq!(canvas_dimension(Some("-0"), 300), 0);
        assert_eq!(canvas_dimension(Some("-5"), 300), 300);
        assert_eq!(canvas_dimension(Some("px"), 300), 300);
        assert_eq!(canvas_dimension(Some("2147483647"), 300), 2147483647);
        assert_eq!(canvas_dimension(Some("4294967296"), 300), 300);
        assert_eq!(canvas_dimension(None, 150), 150);
    }
}

/// HTML's translation mode: the nearest HTML element's `translate` (yes or
/// empty: enabled, no: disabled, ASCII case-insensitive) up the parent
/// elements; translate-enabled at the top. Non-HTML elements inherit.
fn translation_enabled(dom: &pyro_dom::Dom, id: pyro_dom::NodeId) -> bool {
    let mut current = Some(id);
    while let Some(el) = current {
        if dom.element(el).is_ok_and(|e| e.is_html()) {
            match dom.get_attribute(el, "translate").ok().flatten() {
                Some(v) if v.is_empty() || v.eq_ignore_ascii_case("yes") => return true,
                Some(v) if v.eq_ignore_ascii_case("no") => return false,
                _ => {}
            }
        }
        current = dom.parent_element(el).ok().flatten();
    }
    true
}
