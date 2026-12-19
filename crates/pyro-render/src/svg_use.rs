use crate::Fetcher;
use blitz_dom::BaseDocument;
use std::{
    collections::HashMap,
    sync::{mpsc, Arc},
    time::Duration,
};

pub(crate) fn resolve(
    doc: &mut BaseDocument,
    base: &str,
    fetcher: &Arc<dyn Fetcher>,
    timeout: Duration,
) -> Result<(), String> {
    doc.set_html_parser_provider(Arc::new(blitz_html::HtmlProvider));
    let mut sources = HashMap::new();
    let base = url::Url::parse(base).ok();
    for id in doc.query_selector_all("use").map_err(|error| format!("{error:?}"))? {
        let Some(el) = doc.get_node(id).and_then(|node| node.element_data()) else { continue };
        if el.name.ns != blitz_dom::ns!(svg) { continue; }
        let Some(href) = el.attrs().iter().find(|attr| &*attr.name.local == "href").map(|attr| attr.value.clone()) else { continue };
        if !href.starts_with('#') && !href.is_empty() {
            resolve_sprite(doc, href, base.as_ref().ok_or("invalid SVG base URL")?, "", &mut sources, fetcher, timeout, 0)?;
        }
    }
    Ok(())
}

/// The text at `address`, through `fetcher` (waits up to `timeout`).
pub(crate) fn fetch_text(fetcher: &Arc<dyn Fetcher>, address: &str, timeout: Duration) -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    fetcher.fetch_with(
        address.to_owned(),
        &crate::FetchOptions::default().for_destination(blitz_traits::net::Destination::Document),
        Box::new(move |result| {
            let _ = tx.send(result);
        }),
    );
    let bytes = rx.recv_timeout(timeout).map_err(|e| e.to_string())??;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn parse_xml_or_html_resource(source: &str) -> Result<(roxmltree::Document<'_>, usize), roxmltree::Error> {
    let opts = || roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
    match roxmltree::Document::parse_with_options(source, opts()) {
        Ok(doc) => Ok((doc, 0)),
        Err(err) => {
            let trimmed = source.trim_start();
            let offset = source.len() - trimmed.len();
            if trimmed.get(..9).is_some_and(|p| p.eq_ignore_ascii_case("<!DOCTYPE")) {
                if let Some(end) = trimmed.find('>') {
                    let skip = offset + end + 1;
                    if let Ok(doc) = roxmltree::Document::parse_with_options(&source[skip..], opts()) {
                        return Ok((doc, skip));
                    }
                }
            }
            Err(err)
        }
    }
}

/// The element of `source` (an SVG document) with id `fragment` (or the root element when
/// `fragment` is `None`, per SVG 2 § 5.6), as source, its id replaced by `local_id` (or
/// split after the root opening tag name when the root has no `id` attribute).
fn definition(source: &str, fragment: Option<&str>) -> Result<(std::ops::Range<usize>, std::ops::Range<usize>), String> {
    let (parsed, base_offset) = parse_xml_or_html_resource(source).map_err(|error| error.to_string())?;
    let symbol = match fragment {
        Some(frag) => parsed
            .descendants()
            .find(|node| node.attribute("id") == Some(frag))
            .ok_or_else(|| format!("missing SVG fragment {frag}"))?,
        None => parsed.root_element(),
    };
    if let Some(id) = symbol.attribute_node("id").map(|a| a.range_value()) {
        Ok((
            (base_offset + symbol.range().start)..(base_offset + id.start),
            (base_offset + id.end)..(base_offset + symbol.range().end),
        ))
    } else {
        let insert = symbol.range().start + 1 + symbol.tag_name().name().len();
        Ok((
            (base_offset + symbol.range().start)..(base_offset + insert),
            (base_offset + insert)..(base_offset + symbol.range().end),
        ))
    }
}

/// Resolves the external `<use href>` values `hrefs` of `doc` (a persistent
/// document) into [`blitz_dom::BaseDocument::svg_sprites`], which the
/// document's `<svg>` elements use when they are rendered; the document's
/// nodes are not changed. Sprite files come from `sources` (by resource
/// scope and URL) or are fetched into it. One that cannot be loaded is
/// left out (its `<use>` draws nothing) and tried again when it changes.
pub(crate) fn resolve_sprites(
    doc: &mut BaseDocument,
    hrefs: Vec<String>,
    base: &str,
    scope: &str,
    sources: &mut HashMap<(String, String), Arc<SvgResource>>,
    fetcher: &Arc<dyn Fetcher>,
    timeout: Duration,
) -> Vec<String> {
    let Ok(base) = url::Url::parse(base) else { return Vec::new() };
    let mut pending = Vec::new();
    let mut changed = false;
    for href in hrefs {
        let before = doc.svg_sprites.len();
        if resolve_sprite(doc, href.clone(), &base, scope, sources, fetcher, timeout, 0).is_err()
            && !pending.contains(&href)
        {
            pending.push(href);
        } else if doc.svg_sprites.len() != before {
            changed = true;
        }
    }
    if changed {
        doc.damage_inline_svgs();
    }
    pending
}

#[allow(clippy::too_many_arguments)]
fn resolve_sprite(doc: &mut BaseDocument, href: String, base: &url::Url, scope: &str,
    sources: &mut HashMap<(String, String), Arc<SvgResource>>, fetcher: &Arc<dyn Fetcher>, timeout: Duration, depth: u8) -> Result<(), String> {
    if depth >= 8 || doc.svg_sprites.contains_key(&href) { return Ok(()); }
    let mut url = base.join(&href).map_err(|error| error.to_string())?;
    // SVG 2 / Chromium security: `<use>` must not load `data:` URLs or cross-origin resources.
    if url.scheme() == "data" || (matches!(url.scheme(), "http" | "https") && url.origin() != base.origin()) {
        return Ok(());
    }
    let fragment = url.fragment().filter(|f| !f.is_empty()).map(str::to_owned);
    url.set_fragment(None);
    let key = (scope.to_owned(), url.to_string());
    let source = match sources.get(&key).filter(|resource| resource.belongs_to(&doc.raster_budget)) {
        Some(source) => source.clone(),
        None => {
            let text = fetch_text(fetcher, &key.1, timeout)?;
            if text.len() > 8 << 20 { return Ok(()); }
            let Some(source) = SvgResource::new(text.into_bytes(), false, &doc.raster_budget) else { return Ok(()) };
            let Some(source) = blitz_dom::util::prepare_sprite(source, &doc.raster_budget) else { return Ok(()) };
            let source = Arc::new(source);
            if !retain_source(sources, key, source.clone(), |(scope, url)| scope.capacity() + url.capacity()) { return Ok(()); }
            source
        }
    };
    let text = std::str::from_utf8(&source.bytes).map_err(|error| error.to_string())?;
    let (prefix, suffix) = definition(text, fragment.as_deref())?;
    if !source.bindings.is_empty() {
        let mut images = doc.svg_images.write().unwrap();
        for (name, image) in &source.bindings {
            if !images.contains_key(name) && !retain_source(&mut images, name.clone(), image.clone(), String::capacity) { return Ok(()); }
        }
    }
    static NEXT_SPRITE_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let local = format!("pyro-sprite-{}", NEXT_SPRITE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed));

    // Resolve nested external `<use>` / `<image>` references and `:target` styles inside the sprite.
    let mut rewritten_source: Option<(Arc<SvgResource>, std::ops::Range<usize>, std::ops::Range<usize>)> = None;
    if let Ok(parsed) = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() },
    ) {
        let mut target_styles = String::new();
        if fragment.is_some() {
            for node in parsed.descendants().filter(|n| n.is_element() && n.tag_name().name() == "style") {
                if let Some(css) = node.text() {
                    if css.contains(":target") {
                        target_styles.push_str("<style>");
                        target_styles.push_str(&css.replace(":target", &format!("#{local}")));
                        target_styles.push_str("</style>");
                    }
                }
            }
        }
        let elem_range = prefix.start..suffix.end;
        let mut attr_rewrites: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for node in parsed.descendants().filter(|n| n.is_element() && n.range().start >= elem_range.start && n.range().end <= elem_range.end) {
            let tag = node.tag_name().name();
            if tag == "use" {
                if let Some(attr) = node.attributes().find(|a| a.name() == "href") {
                    let val = attr.value().trim();
                    if !val.is_empty() && !val.starts_with('#') {
                        if let Ok(abs) = url.join(val) {
                            let abs_str = abs.to_string();
                            let _ = resolve_sprite(doc, abs_str.clone(), &url, scope, sources, fetcher, timeout, depth + 1);
                            if let Some(nested) = doc.svg_sprites.get(&abs_str) {
                                attr_rewrites.push((attr.range_value(), format!("#{}", nested.local)));
                            }
                        }
                    }
                }
            } else if matches!(tag, "image" | "feImage") {
                if let Some(attr) = node.attributes().find(|a| a.name() == "href") {
                    let val = attr.value().trim();
                    if is_external_image(val) {
                        if let Ok(abs) = url.join(val) {
                            let abs_str = abs.to_string();
                            if !doc.svg_images.read().unwrap().contains_key(&abs_str) {
                                let img_key = (scope.to_owned(), abs_str.clone());
                                let data = match sources.get(&img_key).filter(|s| s.belongs_to(&doc.raster_budget)) {
                                    Some(d) => Some(d.clone()),
                                    None => fetch_image(fetcher, &abs_str, timeout).ok().and_then(|resp| {
                                        if resp.body.is_empty() || resp.body.len() > (8 << 20) { return None; }
                                        let d = Arc::new(SvgResource::new(resp.body, resp.opaque, &doc.raster_budget)?);
                                        retain_source(sources, img_key, d.clone(), |(s, u)| s.capacity() + u.capacity());
                                        Some(d)
                                    }),
                                };
                                if let Some(data) = data {
                                    retain_source(&mut doc.svg_images.write().unwrap(), abs_str.clone(), data, String::capacity);
                                }
                            }
                            attr_rewrites.push((attr.range_value(), abs_str));
                        }
                    }
                }
            }
        }
        if !target_styles.is_empty() || !attr_rewrites.is_empty() {
            attr_rewrites.sort_by_key(|(r, _)| r.start);
            let mut out = String::with_capacity(target_styles.len() + elem_range.len() + 64);
            out.push_str(&target_styles);
            let new_prefix_start = 0usize;
            let mut cursor = elem_range.start;
            let mut new_prefix_end = target_styles.len() + (prefix.end - elem_range.start);
            let mut new_suffix_start = target_styles.len() + (suffix.start - elem_range.start);
            for (r, repl) in attr_rewrites {
                if r.start < cursor || r.end > elem_range.end { continue; }
                out.push_str(&text[cursor..r.start]);
                if r.end <= prefix.end {
                    let delta = repl.len() as isize - (r.end - r.start) as isize;
                    new_prefix_end = (new_prefix_end as isize + delta) as usize;
                    new_suffix_start = (new_suffix_start as isize + delta) as usize;
                }
                out.push_str(&repl);
                cursor = r.end;
            }
            out.push_str(&text[cursor..elem_range.end]);
            let new_suffix_end = out.len();
            if let Some(res) = SvgResource::new(out.into_bytes(), false, &doc.raster_budget) {
                rewritten_source = Some((Arc::new(res), new_prefix_start..new_prefix_end, new_suffix_start..new_suffix_end));
            }
        }
    }

    let (final_source, final_prefix, final_suffix) = rewritten_source.unwrap_or((source, prefix, suffix));
    let Ok(charge) = doc.raster_budget.reserve(href.capacity() + local.capacity() + std::mem::size_of::<(String, blitz_dom::util::SvgSprite)>()) else { return Ok(()) };
    doc.svg_sprites.insert(href, blitz_dom::util::SvgSprite { local, source: final_source, prefix: final_prefix, suffix: final_suffix, charge });
    Ok(())
}

/// Whether an SVG `<image>`/`<feImage>` href names a resource usvg cannot load itself (not an
/// element of the document, not a `data:` URL).
pub(crate) fn is_external_image(href: &str) -> bool {
    let href = href.trim();
    !href.is_empty() && !href.starts_with('#') && !href.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:"))
}

/// The bytes at `address`, through `fetcher` (waits up to `timeout`).
fn fetch_image(fetcher: &Arc<dyn Fetcher>, address: &str, timeout: Duration) -> Result<crate::Fetched, String> {
    let (tx, rx) = mpsc::channel();
    fetcher.fetch_final(
        address.to_owned(),
        &crate::FetchOptions::default().for_destination(blitz_traits::net::Destination::Image),
        Box::new(move |result| {
            let _ = tx.send(result);
        }),
    );
    rx.recv_timeout(timeout).map_err(|e| e.to_string())?
}

use blitz_dom::util::SvgResource;
fn retain_source<Key: Eq + std::hash::Hash>(map: &mut HashMap<Key, Arc<SvgResource>>, key: Key, bytes: Arc<SvgResource>, key_bytes: impl Fn(&Key) -> usize) -> bool {
    const BUDGET: usize = 32 << 20;
    let charge = |key: &Key, resource: &SvgResource| key_bytes(key).saturating_add(resource.retained_bytes()).saturating_add(128);
    let needed = charge(&key, &bytes);
    if needed > BUDGET { return false; }
    if map.len() >= 256 || map.iter().map(|(key, bytes)| charge(key, bytes)).sum::<usize>() > BUDGET - needed { map.clear(); }
    map.insert(key, bytes);
    true
}

/// Resolves the external SVG `<image>`/`<feImage>` hrefs `hrefs` of `doc` into
/// [`blitz_dom::BaseDocument::svg_images`] by reference, which its `<svg>` elements use
/// when they are rendered. Resources come from `sources` (by resource scope and URL) or are
/// fetched into it; one that cannot be loaded is left out (usvg draws nothing for it).
pub(crate) fn resolve_images(
    doc: &mut BaseDocument,
    hrefs: Vec<String>,
    base: &str,
    scope: &str,
    sources: &mut HashMap<(String, String), Arc<SvgResource>>,
    fetcher: &Arc<dyn Fetcher>,
    timeout: Duration,
) -> Vec<String> {
    const MAX_BYTES: usize = 8 << 20;
    let Ok(base) = url::Url::parse(base) else { return Vec::new() };
    let mut changed = false;
    let mut pending = Vec::new();
    for href in hrefs {
        if doc.svg_images.read().unwrap().contains_key(&href) {
            continue;
        }
        let Ok(url) = base.join(href.trim()) else { continue };
        let key = (scope.to_owned(), url.to_string());
        let data = match sources.get(&key).filter(|source| source.belongs_to(&doc.raster_budget)) {
            Some(data) => data.clone(),
            None => {
                let Ok(response) = fetch_image(fetcher, &key.1, timeout) else {
                    if !pending.contains(&href) {
                        pending.push(href);
                    }
                    continue;
                };
                if response.body.is_empty() || response.body.len() > MAX_BYTES {
                    continue;
                }
                let Some(data) = SvgResource::new(response.body, response.opaque, &doc.raster_budget)
                    .map(|r| r.with_content_dpr(response.content_dpr))
                else { continue };
                let data = Arc::new(data);
                if !retain_source(sources, key, data.clone(), |(scope, url)| scope.capacity() + url.capacity()) { continue; }
                data
            }
        };
        changed |= retain_source(&mut doc.svg_images.write().unwrap(), href, data, String::capacity);
    }
    if changed {
        doc.damage_inline_svgs();
    }
    pending
}

/// The external SVG `<image>`/`<feImage>` hrefs of a fresh document. (Walked, not selected: a
/// type selector does not match `feImage` in an HTML document.)
pub(crate) fn image_hrefs(doc: &BaseDocument) -> Vec<String> {
    let mut hrefs: Vec<String> = Vec::new();
    let mut stack = vec![doc.root_node().id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else { continue };
        stack.extend(node.children.iter().copied());
        let Some(el) = node.element_data() else { continue };
        if el.name.ns != blitz_dom::ns!(svg) || !matches!(&*el.name.local, "image" | "feImage") {
            continue;
        }
        for attr in el.attrs() {
            if &*attr.name.local == "href" && is_external_image(&attr.value) && !hrefs.contains(&attr.value) {
                hrefs.push(attr.value.clone());
            }
        }
    }
    hrefs
}

#[cfg(test)]
mod image_tests {
    #[test]
    fn absolute_image_with_foreign_base_shares_the_cached_resource() {
        use super::*;
        struct Image;
        impl Fetcher for Image {
            fn fetch(&self, url: String, done: Box<dyn FnOnce(Result<Vec<u8>, String>) + Send>) {
                assert_eq!(url, "https://document.test/image.gif");
                done(Ok(b"GIF89a".to_vec()));
            }
        }
        let fetcher: Arc<dyn Fetcher> = Arc::new(Image);
        let mut sources = HashMap::new();
        let mut document = BaseDocument::new(blitz_dom::DocumentConfig::default());
        let href = "https://document.test/image.gif";
        resolve_images(&mut document, vec![href.into()], "https://base.test/", "document", &mut sources, &fetcher, Duration::from_secs(1));
        assert!(Arc::ptr_eq(&document.svg_images.read().unwrap()[href], sources.values().next().unwrap()));
    }
    #[test]
    fn resource_retention_is_byte_bounded() {
        let mut resources = super::HashMap::new();
        let page = pyro_raster::PageRasters::default();
        for index in 0..12 {
            let data = super::Arc::new(super::SvgResource::new(vec![index; 7 << 20], false, &page).unwrap());
            assert!(super::retain_source(&mut resources, index.to_string(), data, String::capacity));
            assert!(resources.values().map(|data| data.bytes.capacity()).sum::<usize>() <= 32 << 20);
            assert_eq!(resources.values().map(|data| data.bytes.capacity() + std::mem::size_of::<pyro_raster::SourceLease>()).sum::<usize>(), page.used());
        }
    }
}
