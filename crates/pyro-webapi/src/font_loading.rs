//! CSS Font Loading 3: `FontFace`, `FontFaceSet` (`document.fonts`, `self.fonts` in workers) and
//! `FontFaceSetLoadEvent`, made in JS (font_loading.js) on a realm's first use. Stylo parses
//! descriptors, sources and the `font` shorthand (`pyro_dom::font_face`); font data is checked
//! with skrifa after WOFF/WOFF2 decompression.
//!
//! A document's set renders: its script-added faces go to the style engine as `@font-face`
//! rules (`StyleEngine::set_script_fonts`), a loaded face's bytes as a `data:` URL, an unloaded
//! one's own `url()` sources (the layout engine loads those when text uses them, as for a
//! CSS-connected face). The set's CSS-connected faces are the `@font-face` rules of the
//! document's sheets.

use std::rc::Rc;

use base64::Engine as _;
use pyro_js::{JsResult, Object, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::page::PageDom;

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpFontLoading",
    source: include_str!("font_loading.js"),
    url: "pyro://internal/font_loading.js",
    natives: Some(natives),
};

/// `FontFace`, `FontFaceSet` and `FontFaceSetLoadEvent` on a window or worker global.
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    crate::lazy_module::lazy_globals!(
        def,
        MODULE,
        "FontFace",
        "FontFaceFeatures",
        "FontFaceVariationAxis",
        "FontFaceVariations",
        "FontFacePalette",
        "FontFacePalettes",
        "FontFaceSet",
        "FontFaceSetLoadEvent"
    );
}

/// `document.fonts` / `self.fonts`: the realm's set.
pub(crate) fn fonts<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Value<'s>> {
    MODULE.module(s, page)?.get("fonts")
}

/// pyro: `bytes` as a renderer reads them: WOFF and WOFF2 decompressed, `None` when that fails.
pub(crate) fn sfnt_bytes(bytes: Vec<u8>) -> Option<Vec<u8>> {
    match bytes.get(..4) {
        Some(b"wOFF") => wuff::decompress_woff1(&bytes).ok(),
        Some(b"wOF2") => wuff::decompress_woff2(&bytes).ok(),
        _ => Some(bytes),
    }
}

/// Whether `bytes` is font data a face can use: an OpenType/TrueType font or collection, WOFF or
/// WOFF2 compressed or not, whose tables parse.
pub fn is_font(bytes: &[u8]) -> bool {
    let decompressed;
    let data = match bytes.get(..4) {
        Some(b"wOFF") => {
            let Ok(d) = wuff::decompress_woff1(bytes) else { return false };
            decompressed = d;
            &decompressed[..]
        }
        Some(b"wOF2") => {
            let Ok(d) = wuff::decompress_woff2(bytes) else { return false };
            decompressed = d;
            &decompressed[..]
        }
        _ => bytes,
    };
    use skrifa::raw::{FileRef, TableProvider};
    let font = match FileRef::new(data) {
        Ok(FileRef::Font(f)) => f,
        Ok(FileRef::Collection(c)) => match c.get(0) {
            Ok(f) => f,
            Err(_) => return false,
        },
        Err(_) => return false,
    };
    // What a renderer needs of every font: its header, metrics and character map.
    font.head().is_ok() && font.hhea().is_ok() && font.maxp().is_ok() && font.cmap().is_ok()
}

fn strings<'s>(s: &Scope<'s>, items: &[&str]) -> JsResult<Object<'s>> {
    let values: Vec<Value<'s>> = items.iter().map(|t| s.string(t)).collect();
    s.array(&values)
}

fn source_list<'s>(s: &Scope<'s>, list: &[pyro_dom::font_face::FontSource]) -> JsResult<Object<'s>> {
    use pyro_dom::font_face::FontSource;
    let mut out = Vec::new();
    for source in list {
        out.push(match source {
            // (Its `cross-origin()` and `integrity()` too, empty for none: `urlState` names the request by them.)
            FontSource::Url(url, _, m) => {
                strings(s, &["url", url, m.crossorigin.as_deref().unwrap_or(""), m.integrity.as_deref().unwrap_or("")])?.value()
            }
            FontSource::Local(name) => strings(s, &["local", name])?.value(),
        });
    }
    s.array(&out)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let natives = s.object();
    // descriptor(name, value): `value` as the `@font-face` descriptor `name`, serialized, or null.
    let f = s.function("descriptor", |s, _this, a| {
        let name = crate::util::dom_string(a.get(0))?;
        let value = crate::util::dom_string(a.get(1))?;
        Ok(match pyro_dom::font_face::descriptor(&name, &value) {
            Some(v) => s.string(&v),
            None => s.null(),
        })
    })?;
    natives.set_atom("descriptor", f.value())?;
    // fetch(url, init): fetch() of a FontFace source, as a "font" request (CSP: font-src, not
    // connect-src, and preload-claimed when a matching `<link rel=preload as=font>` exists).
    let inner = crate::fetch::internal_fetch(s, pyro_net::csp::RequestDest::Font)?;
    let inner_ref = pyro_js::Persistent::new(s, inner.value());
    let f = s.function("fetch", move |s, this, args| {
        fn call_font_fetch<'s>(
            s: &Scope<'s>,
            inner_ref: &pyro_js::Persistent,
            this: Value<'s>,
            input: Value<'s>,
            init: Option<Value<'s>>,
        ) -> JsResult<Value<'s>> {
            let Some(func) = inner_ref.get(s).as_object() else {
                return Err(pyro_js::JsError::Type("Failed to fetch".into()));
            };
            let args_vec = match init {
                Some(i) => vec![input, i],
                None => vec![input],
            };
            func.call(this.as_object(), &args_vec)
        }
        let input = args.get(0);
        let has_init = args.len() >= 2 && !args.get(1).is_undefined();
        let init = args.get(1);
        if !input.is_string() {
            return call_font_fetch(s, &inner_ref, this, input, has_init.then_some(init));
        }
        let page = crate::target::page_of(s)?;
        let raw_url = crate::util::dom_string(input)?;
        let resolved = crate::html::resolve_url(&page.dom.borrow(), page.document(), &raw_url);
        let Ok(mut parsed) = pyro_net::Url::parse(&resolved) else {
            return call_font_fetch(s, &inner_ref, this, input, has_init.then_some(init));
        };
        parsed.set_fragment(None);
        let url = parsed.to_string();
        let credentials = if init.is_object() {
            let creds = init.as_object().unwrap().get("credentials")?;
            if creds.is_string() && crate::util::dom_string(creds)?.eq_ignore_ascii_case("include") {
                pyro_net::Credentials::Include
            } else {
                pyro_net::Credentials::SameOrigin
            }
        } else {
            pyro_net::Credentials::SameOrigin
        };
        let integrity = if init.is_object() {
            let integ = init.as_object().unwrap().get("integrity")?;
            if integ.is_string() {
                let val = crate::util::dom_string(integ)?;
                (!val.is_empty()).then_some(val)
            } else {
                None
            }
        } else {
            None
        };
        let crossorigin = Some(match credentials {
            pyro_net::Credentials::Include => "use-credentials".to_owned(),
            _ => "anonymous".to_owned(),
        });
        let doc_origin = page.document_url();
        let same_origin = pyro_net::Url::parse(&doc_origin)
            .ok()
            .is_some_and(|u| u.origin() == parsed.origin());
        let claim_req = crate::page::PreloadClaimRequest {
            url,
            destination: pyro_net::csp::RequestDest::Font,
            crossorigin,
            credentials,
            referrer: page.client_referrer().map(|u| u.to_string()),
            referrer_policy: page.referrer_policy(),
            integrity,
            csp: None,
        };
        let deferred = s.deferred()?;
        let promise = deferred.promise.get(s);
        let realm = s.realm().downgrade();
        let pending = std::rc::Rc::new(std::cell::RefCell::new(Some((
            deferred,
            pyro_js::Persistent::new(s, inner_ref.get(s)),
            pyro_js::Persistent::new(s, input),
            has_init.then(|| pyro_js::Persistent::new(s, init)),
        ))));
        let pending_cb = pending.clone();
        if !page.claim_preload_resource(
            claim_req,
            Box::new(move |claimed| {
                let Some((deferred, inner_cb, input_cb, init_cb)) = pending_cb.borrow_mut().take() else {
                    return;
                };
                let Some(realm) = realm.upgrade().filter(|r| !r.is_disposed()) else {
                    return;
                };
                let Ok(s) = realm.scope() else {
                    return;
                };
                match claimed {
                    None => {
                        let Some(func) = inner_cb.get(&s).as_object() else {
                            let _ = deferred.reject(&s, pyro_js::JsError::Type("Failed to fetch".into()).to_value(&s));
                            return;
                        };
                        let mut call_args = vec![input_cb.get(&s)];
                        if let Some(init_cb) = init_cb {
                            call_args.push(init_cb.get(&s));
                        }
                        match func.call(None, &call_args) {
                            Ok(p) => {
                                let d = std::rc::Rc::new(deferred);
                                let d_ok = d.clone();
                                let d_err = d;
                                let _ = s.then(
                                    p,
                                    move |s, v| {
                                        let _ = d_ok.resolve(s, v);
                                    },
                                    move |s, e| {
                                        let _ = d_err.reject(s, e);
                                    },
                                );
                            }
                            Err(e) => {
                                let _ = deferred.reject(&s, e.to_value(&s));
                            }
                        }
                    }
                    Some(Ok(resp)) => {
                        if resp.opaque || (!same_origin && !resp.cors_same_origin) {
                            let _ = deferred.reject(&s, pyro_js::JsError::Type("Failed to fetch".into()).to_value(&s));
                            return;
                        }
                        let Ok(u8_arr) = s.uint8_array(&resp.body) else {
                            let _ = deferred.reject(&s, pyro_js::JsError::Type("Failed to fetch".into()).to_value(&s));
                            return;
                        };
                        let Ok(ab) = u8_arr.get("buffer") else {
                            let _ = deferred.reject(&s, pyro_js::JsError::Type("Failed to fetch".into()).to_value(&s));
                            return;
                        };
                        let ab_ref = pyro_js::Persistent::new(&s, ab);
                        let res_obj = s.object();
                        let _ = res_obj.set("ok", s.boolean((200..=299).contains(&resp.status)));
                        let _ = res_obj.set("status", s.number(resp.status as f64));
                        if let Ok(ab_fn) = s.function("arrayBuffer", move |s, _this, _args| {
                            let d = s.deferred()?;
                            d.resolve(s, ab_ref.get(s))?;
                            Ok(d.promise.get(s))
                        }) {
                            let _ = res_obj.set("arrayBuffer", ab_fn.value());
                        }
                        let _ = deferred.resolve(&s, res_obj.value());
                    }
                    Some(Err(_)) => {
                        let _ = deferred.reject(&s, pyro_js::JsError::Type("Failed to fetch".into()).to_value(&s));
                    }
                }
            }),
        ) {
            drop(pending.borrow_mut().take());
            return call_font_fetch(s, &inner_ref, this, input, has_init.then_some(init));
        }
        Ok(promise)
    })?;
    natives.set_atom("fetch", f.value())?;
    // sources(text, base): the source string as [kind, url-or-name] pairs, or null.
    let f = s.function("sources", |s, _this, a| {
        let text = crate::util::dom_string(a.get(0))?;
        let base = crate::util::dom_string(a.get(1))?;
        Ok(match pyro_dom::font_face::sources(&text, &base) {
            Some(list) => source_list(s, &list)?.value(),
            None => s.null(),
        })
    })?;
    natives.set_atom("sources", f.value())?;
    // isFont(buffer): whether the bytes are a usable font.
    let f = s.function("isFont", |s, _this, a| {
        let bytes = crate::encoding::buffer_source_bytes(s, a.get(0))?.unwrap_or_default();
        Ok(s.boolean(is_font(&bytes)))
    })?;
    natives.set_atom("isFont", f.value())?;
    // fontQuery(font): {families, style, weight, stretch} of the `font` shorthand, or null.
    let f = s.function("fontQuery", |s, _this, a| {
        let font = crate::util::dom_string(a.get(0))?;
        let Some(q) = pyro_dom::font_face::font_query(&font) else { return Ok(s.null()) };
        let o = s.object();
        let families: Vec<&str> = q.families.iter().map(String::as_str).collect();
        o.set_atom("families", strings(s, &families)?.value())?;
        o.set_atom("style", s.string(&q.style))?;
        o.set_atom("weight", s.string(&q.weight))?;
        o.set_atom("stretch", s.string(&q.stretch))?;
        Ok(o.value())
    })?;
    natives.set_atom("fontQuery", f.value())?;
    // cssFaces(): the document's `@font-face` rules as [family, [[descriptor, value]...],
    // [[kind, url-or-name]...]], in order.
    let f = s.function("cssFaces", |s, _this, _a| {
        let page = crate::target::page_of(s)?;
        let faces = page.css_font_faces();
        let mut out = Vec::new();
        for face in faces.iter() {
            let mut descriptors = Vec::new();
            for (name, value) in &face.descriptors {
                descriptors.push(strings(s, &[name, value])?.value());
            }
            out.push(
                s.array(&[s.string(&face.family), s.array(&descriptors)?.value(), source_list(s, &face.sources)?.value()])?
                    .value(),
            );
        }
        Ok(s.array(&out)?.value())
    })?;
    natives.set_atom("cssFaces", f.value())?;
    // urlState(url, crossorigin, integrity): "loaded", "loading" or "error" when the layout engine
    // has, is fetching or failed to get the font at `url` as the `url()` with that `cross-origin()`
    // and `integrity()` ("" for none) asks, else null.
    let f = s.function("urlState", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let url = crate::util::dom_string(a.get(0))?;
        let modifier = |i: usize| -> JsResult<Option<String>> {
            let v = a.get(i);
            if v.is_undefined() {
                return Ok(None);
            }
            Ok(Some(crate::util::dom_string(v)?).filter(|v| !v.is_empty()))
        };
        let modifiers = pyro_dom::font_face::FontRequestModifiers { crossorigin: modifier(1)?, integrity: modifier(2)? };
        Ok(match page.font_url_status(&url, &modifiers) {
            Some(status) => s.string(status),
            None => s.null(),
        })
    })?;
    natives.set_atom("urlState", f.value())?;
    // enginePending(): whether web fonts the layout engine uses are still loading.
    let f = s.function("enginePending", |s, _this, _a| {
        let page = crate::target::page_of(s)?;
        Ok(s.boolean(page.fonts_pending()))
    })?;
    natives.set_atom("enginePending", f.value())?;
    // loading(delta): a `FontFace` load of the document started (+1) or ended (-1); loads in
    // flight delay the load event (PageDom::fonts_delay_load).
    let f = s.function("loading", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let delta = a.get(0).to_number()? as i64;
        page.font_loads.set((i64::from(page.font_loads.get()) + delta).max(0) as u32);
        Ok(s.undefined())
    })?;
    natives.set_atom("loading", f.value())?;
    // register(entries): the document set's script-added faces, each [family, [[descriptor,
    // value]...], buffer-or-null, [[kind, url]...]], become the style engine's font faces.
    let f = s.function("register", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let entries = a.get(0).as_object().ok_or_else(|| pyro_js::JsError::Type("register: not an array".into()))?;
        let count = crate::util::to_u32(entries.get("length")?)?;
        let mut css = String::new();
        for i in 0..count {
            let Some(entry) = entries.get_index(i)?.as_object() else { continue };
            let family = crate::util::dom_string(entry.get_index(0)?)?;
            let mut descriptors = Vec::new();
            if let Some(list) = entry.get_index(1)?.as_object() {
                for j in 0..crate::util::to_u32(list.get("length")?)? {
                    let Some(pair) = list.get_index(j)?.as_object() else { continue };
                    descriptors
                        .push((crate::util::dom_string(pair.get_index(0)?)?, crate::util::dom_string(pair.get_index(1)?)?));
                }
            }
            if let Some(bytes) = crate::encoding::buffer_source_bytes(s, entry.get_index(2)?)? {
                let url = format!(
                    "data:application/octet-stream;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(&bytes)
                );
                css.push_str(&pyro_dom::font_face::face_rule(&family, &descriptors, &[url]));
            } else if let Some(list) = entry.get_index(3)?.as_object() {
                let mut urls = Vec::new();
                for j in 0..crate::util::to_u32(list.get("length")?)? {
                    let Some(pair) = list.get_index(j)?.as_object() else { continue };
                    if crate::util::dom_string(pair.get_index(0)?)? == "url" {
                        urls.push(crate::util::dom_string(pair.get_index(1)?)?);
                    }
                }
                if !urls.is_empty() {
                    css.push_str(&pyro_dom::font_face::face_rule(&family, &descriptors, &urls));
                }
            }
        }
        page.set_script_fonts(if css.is_empty() { None } else { Some(css.into()) });
        Ok(s.undefined())
    })?;
    natives.set_atom("register", f.value())?;
    // pyro: canvasFaces(entries): the realm's set (a document's or a worker's), entries as for
    // `register`; the loaded ones (with bytes) are the faces canvas text draws with.
    let f = s.function("canvasFaces", |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let entries = a.get(0).as_object().ok_or_else(|| pyro_js::JsError::Type("canvasFaces: not an array".into()))?;
        let count = crate::util::to_u32(entries.get("length")?)?;
        let mut faces = Vec::new();
        for i in 0..count {
            let Some(entry) = entries.get_index(i)?.as_object() else { continue };
            let family = crate::util::dom_string(entry.get_index(0)?)?;
            let mut width = None;
            if let Some(list) = entry.get_index(1)?.as_object() {
                for j in 0..crate::util::to_u32(list.get("length")?)? {
                    let Some(pair) = list.get_index(j)?.as_object() else { continue };
                    let name = crate::util::dom_string(pair.get_index(0)?)?;
                    if name == "font-stretch" || name == "font-width" {
                        let val = crate::util::dom_string(pair.get_index(1)?)?;
                        width = parse_stretch_ratio(&val);
                    }
                }
            }
            let Some(bytes) = crate::encoding::buffer_source_bytes(s, entry.get_index(2)?)? else { continue };
            let Some(bytes) = sfnt_bytes(bytes) else { continue };
            faces.push(pyro_canvas::text::WebFace::new(family, bytes).with_width(width));
        }
        page.set_canvas_faces(faces);
        Ok(s.undefined())
    })?;
    natives.set_atom("canvasFaces", f.value())?;
    Ok(natives)
}

/// Parses a CSS `font-stretch` / `font-width` keyword or percentage into a width ratio
/// (`1.0` for `normal`, `0.5` for `ultra-condensed`, `2.0` for `ultra-expanded`).
pub(crate) fn parse_stretch_ratio(value: &str) -> Option<f32> {
    let v = value.trim().to_ascii_lowercase();
    match v.as_str() {
        "ultra-condensed" => Some(0.5),
        "extra-condensed" => Some(0.625),
        "condensed" => Some(0.75),
        "semi-condensed" => Some(0.875),
        "normal" => Some(1.0),
        "semi-expanded" => Some(1.125),
        "expanded" => Some(1.25),
        "extra-expanded" => Some(1.5),
        "ultra-expanded" => Some(2.0),
        _ => v
            .split_whitespace()
            .next()
            .and_then(|tok| tok.strip_suffix('%'))
            .and_then(|n| n.parse::<f32>().ok())
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|n| n / 100.0),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn font_data_is_checked() {
        assert!(!super::is_font(&[0; 8]));
        assert!(!super::is_font(b"wOF2\0\0\0\0"));
        assert!(!super::is_font(&[]));
    }
}
